use base64::Engine;
use iced::futures::{SinkExt, Stream, StreamExt};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub(super) const BASE_URL: &str = "http://127.0.0.1:11434";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OllamaError {
    Unavailable,
    RequestTimeout,
    TransportFailure,
    HttpFailure(u16),
    InvalidModelName,
    ModelNotFound,
    NoModels,
    InvalidResponse,
    EmptyResponse,
    StreamInterrupted,
    PullInterrupted,
}

impl OllamaError {
    pub(super) fn user_message(&self) -> &'static str {
        match self {
            Self::Unavailable => {
                "Cannot connect to local Ollama. Check that Ollama is running and try again."
            }
            Self::RequestTimeout => {
                "Ollama stopped sending data for too long. Partial text was kept; you can retry."
            }
            Self::TransportFailure => {
                "The connection to Ollama failed. Partial text was kept; you can retry."
            }
            Self::HttpFailure(_) => "Ollama could not complete that request. Please try again.",
            Self::InvalidModelName => "Enter a valid Ollama model name, such as llama3.2:latest.",
            Self::ModelNotFound => {
                "The selected model is unavailable. Refresh the model list and choose an installed model."
            }
            Self::NoModels => "No models are available from the local Ollama server.",
            Self::InvalidResponse => "Ollama returned a response this app could not read.",
            Self::EmptyResponse => {
                "The selected model returned an empty response. Please try again."
            }
            Self::StreamInterrupted => {
                "The Ollama connection ended before generation completed. Partial text was kept; you can retry."
            }
            Self::PullInterrupted => {
                "The Ollama pull stream ended before the model download completed. Refresh the model list and try again."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ChatEvent {
    ThinkingActivity,
    Chunk(String),
    Complete,
    Failed(OllamaError),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct ChatMessage {
    pub(super) role: String,
    pub(super) content: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) images: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PullProgress {
    pub(super) status: String,
    pub(super) completed: Option<u64>,
    pub(super) total: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PullEvent {
    Progress(PullProgress),
    Complete,
}

#[derive(Clone)]
pub(super) struct OllamaClient {
    http: Client,
}

impl OllamaClient {
    pub(super) fn new() -> Self {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("valid static Ollama HTTP client configuration");

        Self { http }
    }

    pub(super) async fn list_models(self) -> Result<Vec<String>, OllamaError> {
        let endpoint = format!("{BASE_URL}/api/tags");
        let response = self.http.get(&endpoint).send().await.map_err(|error| {
            eprintln!("Ollama GET /api/tags transport failure: {error}");
            request_error(&error)
        })?;
        let bytes = read_success_body(response, "/api/tags").await?;
        parse_models(&bytes)
    }

    pub(super) async fn delete_model(self, model: String) -> Result<(), OllamaError> {
        if !valid_model_name(&model) {
            return Err(OllamaError::InvalidModelName);
        }
        let response = self
            .http
            .delete(format!("{BASE_URL}/api/delete"))
            .json(&ModelRequest { name: &model })
            .send()
            .await
            .map_err(|error| {
                eprintln!("Ollama DELETE /api/delete transport failure: {error}");
                request_error(&error)
            })?;
        if !response.status().is_success() {
            let status = response.status();
            let bytes = response.bytes().await.map_err(|error| {
                eprintln!("Ollama DELETE /api/delete error body read failure: {error}");
                response_error(&error)
            })?;
            return Err(parse_http_error(status, &bytes, "/api/delete"));
        }
        Ok(())
    }

    pub(super) fn pull_model_stream(
        self,
        model: String,
    ) -> impl Stream<Item = Result<PullEvent, OllamaError>> + 'static {
        iced::stream::channel(1, async move |mut sender| {
            if !valid_model_name(&model) {
                let _ = sender.send(Err(OllamaError::InvalidModelName)).await;
                return;
            }

            let response = match self
                .http
                .post(format!("{BASE_URL}/api/pull"))
                .json(&PullRequest {
                    name: &model,
                    stream: true,
                })
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    eprintln!("Ollama POST /api/pull transport failure: {error}");
                    let _ = sender.send(Err(request_error(&error))).await;
                    return;
                }
            };

            let status = response.status();
            if !status.is_success() {
                let result = match response.bytes().await {
                    Ok(bytes) => parse_http_error(status, &bytes, "/api/pull"),
                    Err(error) => {
                        eprintln!("Ollama POST /api/pull error body read failure: {error}");
                        if error.is_timeout() {
                            OllamaError::RequestTimeout
                        } else {
                            OllamaError::HttpFailure(status.as_u16())
                        }
                    }
                };
                let _ = sender.send(Err(result)).await;
                return;
            }

            let mut body = response.bytes_stream();
            let mut pending = Vec::new();
            let mut complete = false;
            while let Some(next) = body.next().await {
                let bytes = match next {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        eprintln!("Ollama POST /api/pull stream interrupted: {error}");
                        let error = if error.is_timeout() {
                            OllamaError::RequestTimeout
                        } else {
                            OllamaError::PullInterrupted
                        };
                        let _ = sender.send(Err(error)).await;
                        return;
                    }
                };
                pending.extend_from_slice(&bytes);
                if pending.len() > MAX_PULL_EVENT_BYTES && !pending.contains(&b'\n') {
                    let _ = sender.send(Err(OllamaError::InvalidResponse)).await;
                    return;
                }

                while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<_> = pending.drain(..=newline).collect();
                    match parse_pull_event(&line[..line.len() - 1]) {
                        Ok(PullEvent::Progress(progress)) => {
                            if sender
                                .send(Ok(PullEvent::Progress(progress)))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        Ok(PullEvent::Complete) => {
                            let _ = sender.send(Ok(PullEvent::Complete)).await;
                            return;
                        }
                        Err(error) => {
                            let _ = sender.send(Err(error)).await;
                            return;
                        }
                    }
                }
            }

            if !pending.iter().all(u8::is_ascii_whitespace) {
                match parse_pull_event(&pending) {
                    Ok(PullEvent::Progress(progress)) => {
                        let _ = sender.send(Ok(PullEvent::Progress(progress))).await;
                    }
                    Ok(PullEvent::Complete) => {
                        complete = true;
                        let _ = sender.send(Ok(PullEvent::Complete)).await;
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error)).await;
                        return;
                    }
                }
            }
            if !complete {
                let _ = sender.send(Err(OllamaError::PullInterrupted)).await;
            }
        })
    }

    pub(super) async fn model_supports_thinking(self, model: String) -> Result<bool, OllamaError> {
        Ok(self
            .model_capabilities(model)
            .await?
            .iter()
            .any(|capability| capability == "thinking"))
    }

    pub(super) async fn model_supports_vision(self, model: String) -> Result<bool, OllamaError> {
        Ok(self
            .model_capabilities(model)
            .await?
            .iter()
            .any(|capability| capability == "vision"))
    }

    async fn model_capabilities(self, model: String) -> Result<Vec<String>, OllamaError> {
        let response = self
            .http
            .post(format!("{BASE_URL}/api/show"))
            .json(&ShowRequest {
                model: &model,
                verbose: false,
            })
            .send()
            .await
            .map_err(|error| {
                eprintln!("Ollama POST /api/show transport failure: {error}");
                request_error(&error)
            })?;
        let bytes = read_success_body(response, "/api/show").await?;
        parse_model_capabilities(&bytes)
    }

    pub(super) fn chat_stream(
        self,
        model: String,
        messages: Vec<ChatMessage>,
        think: bool,
    ) -> impl Stream<Item = ChatEvent> + 'static {
        iced::stream::channel(1, async move |mut sender| {
            let response = match self
                .http
                .post(format!("{BASE_URL}/api/chat"))
                .json(&ChatRequest {
                    model: &model,
                    messages: &messages,
                    stream: true,
                    think: think.then_some(true),
                })
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    eprintln!("Ollama POST /api/chat transport failure: {error}");
                    let _ = sender.send(ChatEvent::Failed(request_error(&error))).await;
                    return;
                }
            };

            let status = response.status();
            if !status.is_success() {
                let result = match response.bytes().await {
                    Ok(bytes) => parse_http_error(status, &bytes, "/api/chat"),
                    Err(error) => {
                        eprintln!("Ollama POST /api/chat error body read failure: {error}");
                        if error.is_timeout() {
                            OllamaError::RequestTimeout
                        } else {
                            OllamaError::HttpFailure(status.as_u16())
                        }
                    }
                };
                let _ = sender.send(ChatEvent::Failed(result)).await;
                return;
            }

            let mut body = response.bytes_stream();
            let mut pending = Vec::new();
            while let Some(next) = body.next().await {
                let bytes = match next {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        eprintln!("Ollama POST /api/chat stream interrupted: {error}");
                        let _ = sender.send(ChatEvent::Failed(stream_error(&error))).await;
                        return;
                    }
                };

                pending.extend_from_slice(&bytes);
                while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<_> = pending.drain(..=newline).collect();
                    match parse_stream_chunk(&line[..line.len() - 1]) {
                        Ok(Some(chunk)) => {
                            let done = chunk.done;
                            if !send_parsed_chunk(&mut sender, chunk).await {
                                return;
                            }
                            if done {
                                return;
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let _ = sender.send(ChatEvent::Failed(error)).await;
                            return;
                        }
                    }
                }
            }

            if !pending.is_empty() {
                match parse_stream_chunk(&pending) {
                    Ok(Some(chunk)) => {
                        let done = chunk.done;
                        if !send_parsed_chunk(&mut sender, chunk).await {
                            return;
                        }
                        if done {
                            return;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ = sender.send(ChatEvent::Failed(error)).await;
                        return;
                    }
                }
            }

            eprintln!("Ollama POST /api/chat stream ended without a final chunk");
            let _ = sender
                .send(ChatEvent::Failed(OllamaError::StreamInterrupted))
                .await;
        })
    }
}

async fn send_parsed_chunk(
    sender: &mut iced::futures::channel::mpsc::Sender<ChatEvent>,
    chunk: ParsedStreamChunk,
) -> bool {
    if chunk.thinking_activity && sender.send(ChatEvent::ThinkingActivity).await.is_err() {
        return false;
    }
    if let Some(content) = chunk.content
        && !content.is_empty()
        && sender.send(ChatEvent::Chunk(content)).await.is_err()
    {
        return false;
    }

    if chunk.done {
        return sender.send(ChatEvent::Complete).await.is_ok();
    }

    true
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    think: Option<bool>,
}

#[derive(Serialize)]
struct ModelRequest<'a> {
    name: &'a str,
}

#[derive(Serialize)]
struct PullRequest<'a> {
    name: &'a str,
    stream: bool,
}

#[derive(Serialize)]
struct ShowRequest<'a> {
    model: &'a str,
    verbose: bool,
}

#[derive(Deserialize)]
struct ShowResponse {
    #[serde(default)]
    capabilities: Vec<String>,
}

#[derive(Deserialize)]
struct TagsResponse {
    models: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct PullResponse {
    status: Option<String>,
    completed: Option<u64>,
    total: Option<u64>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ModelEntry {
    name: String,
}

#[derive(Deserialize)]
struct StreamChunk {
    #[serde(default)]
    message: Option<StreamMessage>,
    #[serde(default)]
    done: bool,
    error: Option<String>,
}

#[derive(Deserialize)]
struct StreamMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    thinking: Option<String>,
}

#[derive(Debug)]
struct ParsedStreamChunk {
    content: Option<String>,
    thinking_activity: bool,
    done: bool,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: Option<String>,
}

const MAX_PULL_EVENT_BYTES: usize = 1024 * 1024;

async fn read_success_body(
    response: Response,
    endpoint: &'static str,
) -> Result<Vec<u8>, OllamaError> {
    let status = response.status();
    let bytes = response.bytes().await.map_err(|error| {
        eprintln!("Ollama GET {endpoint} response read failure: {error}");
        response_error(&error)
    })?;

    if !status.is_success() {
        return Err(parse_http_error(status, &bytes, endpoint));
    }

    Ok(bytes.to_vec())
}

fn parse_models(bytes: &[u8]) -> Result<Vec<String>, OllamaError> {
    let response: TagsResponse = serde_json::from_slice(bytes).map_err(|error| {
        eprintln!("Ollama /api/tags returned malformed JSON: {error}");
        OllamaError::InvalidResponse
    })?;

    let models: Vec<_> = response
        .models
        .into_iter()
        .map(|entry| entry.name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();

    Ok(models)
}

pub(super) fn valid_model_name(model: &str) -> bool {
    if model.is_empty() || model.len() > 255 || !model.is_ascii() {
        return false;
    }
    let (name, tag) = match model.split_once(':') {
        Some((name, tag)) if !tag.is_empty() && !tag.contains(':') => (name, Some(tag)),
        Some(_) => return false,
        None => (model, None),
    };
    let mut segments = name.split('/');
    let valid_segment = |segment: &str| {
        !segment.is_empty()
            && segment.as_bytes()[0].is_ascii_alphanumeric()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    segments.all(valid_segment)
        && valid_segment(name.rsplit('/').next().unwrap_or_default())
        && tag.is_none_or(valid_segment)
}

fn parse_pull_event(bytes: &[u8]) -> Result<PullEvent, OllamaError> {
    if bytes.len() > MAX_PULL_EVENT_BYTES {
        return Err(OllamaError::InvalidResponse);
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(OllamaError::InvalidResponse);
    }
    let response: PullResponse = serde_json::from_slice(bytes).map_err(|error| {
        eprintln!("Ollama /api/pull stream returned malformed JSON: {error}");
        OllamaError::InvalidResponse
    })?;
    if let Some(detail) = response.error {
        eprintln!("Ollama /api/pull stream error: {detail}");
        return Err(if is_model_not_found(&detail) {
            OllamaError::ModelNotFound
        } else {
            OllamaError::HttpFailure(StatusCode::INTERNAL_SERVER_ERROR.as_u16())
        });
    }
    let status = response
        .status
        .filter(|status| !status.trim().is_empty())
        .ok_or(OllamaError::InvalidResponse)?;
    if status == "success" {
        return Ok(PullEvent::Complete);
    }
    if response.completed.is_some() != response.total.is_some() {
        return Err(OllamaError::InvalidResponse);
    }
    if response
        .completed
        .zip(response.total)
        .is_some_and(|(completed, total)| completed > total)
    {
        return Err(OllamaError::InvalidResponse);
    }
    Ok(PullEvent::Progress(PullProgress {
        status,
        completed: response.completed,
        total: response.total,
    }))
}

fn parse_stream_chunk(bytes: &[u8]) -> Result<Option<ParsedStreamChunk>, OllamaError> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }

    let chunk: StreamChunk = serde_json::from_slice(bytes).map_err(|error| {
        eprintln!("Ollama /api/chat stream returned malformed JSON: {error}");
        OllamaError::InvalidResponse
    })?;

    if let Some(detail) = chunk.error {
        eprintln!("Ollama /api/chat stream error: {detail}");
        return Err(if is_model_not_found(&detail) {
            OllamaError::ModelNotFound
        } else {
            OllamaError::HttpFailure(StatusCode::INTERNAL_SERVER_ERROR.as_u16())
        });
    }

    let (content, thinking_activity) = chunk.message.map_or((None, false), |message| {
        (
            (!message.content.is_empty()).then_some(message.content),
            message
                .thinking
                .is_some_and(|thinking| !thinking.is_empty()),
        )
    });
    if content.is_none() && !thinking_activity && !chunk.done {
        eprintln!("Ollama /api/chat stream chunk had neither content nor completion");
        return Err(OllamaError::InvalidResponse);
    }

    Ok(Some(ParsedStreamChunk {
        content,
        thinking_activity,
        done: chunk.done,
    }))
}

fn parse_model_capabilities(bytes: &[u8]) -> Result<Vec<String>, OllamaError> {
    let response: ShowResponse = serde_json::from_slice(bytes).map_err(|error| {
        eprintln!("Ollama /api/show returned malformed JSON: {error}");
        OllamaError::InvalidResponse
    })?;
    Ok(response.capabilities)
}

pub(super) fn encode_image_payload(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn parse_http_error(status: StatusCode, bytes: &[u8], endpoint: &str) -> OllamaError {
    let detail = serde_json::from_slice::<ErrorResponse>(bytes)
        .ok()
        .and_then(|response| response.error);
    eprintln!("Ollama {endpoint} returned HTTP {status}: {detail:?}");

    if status == StatusCode::NOT_FOUND && detail.as_deref().is_some_and(is_model_not_found) {
        OllamaError::ModelNotFound
    } else {
        OllamaError::HttpFailure(status.as_u16())
    }
}

fn request_error(error: &reqwest::Error) -> OllamaError {
    if error.is_timeout() {
        OllamaError::RequestTimeout
    } else if error.is_connect() {
        OllamaError::Unavailable
    } else {
        OllamaError::TransportFailure
    }
}

fn stream_error(error: &reqwest::Error) -> OllamaError {
    if error.is_timeout() {
        OllamaError::RequestTimeout
    } else {
        OllamaError::StreamInterrupted
    }
}

fn response_error(error: &reqwest::Error) -> OllamaError {
    if error.is_timeout() {
        OllamaError::RequestTimeout
    } else {
        OllamaError::TransportFailure
    }
}

fn is_model_not_found(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("model") && message.contains("not found")
}

#[cfg(test)]
mod tests {
    use super::{
        ChatMessage, ChatRequest, ModelRequest, OllamaError, PullEvent, PullProgress, PullRequest,
        encode_image_payload, parse_http_error, parse_model_capabilities, parse_models,
        parse_pull_event, parse_stream_chunk, valid_model_name,
    };
    use reqwest::StatusCode;

    #[test]
    fn parses_available_model_names() {
        assert_eq!(
            parse_models(br#"{"models":[{"name":"qwen3:4b"},{"name":"llama3:8b"}]}"#),
            Ok(vec!["qwen3:4b".into(), "llama3:8b".into()])
        );
    }

    #[test]
    fn accepts_empty_and_rejects_malformed_model_lists() {
        assert_eq!(parse_models(br#"{"models":[]}"#), Ok(Vec::new()));
        assert_eq!(parse_models(b"not json"), Err(OllamaError::InvalidResponse));
    }

    #[test]
    fn parses_pull_progress_and_completion_events() {
        assert_eq!(
            parse_pull_event(
                br#"{"status":"downloading digest abc","completed":512,"total":1024}"#
            ),
            Ok(PullEvent::Progress(PullProgress {
                status: "downloading digest abc".into(),
                completed: Some(512),
                total: Some(1024),
            }))
        );
        assert_eq!(
            parse_pull_event(br#"{"status":"pulling manifest"}"#),
            Ok(PullEvent::Progress(PullProgress {
                status: "pulling manifest".into(),
                completed: None,
                total: None,
            }))
        );
        assert_eq!(
            parse_pull_event(br#"{"status":"success"}"#),
            Ok(PullEvent::Complete)
        );
    }

    #[test]
    fn rejects_failed_malformed_and_incomplete_pull_events() {
        assert_eq!(
            parse_pull_event(br#"{"error":"model not found"}"#),
            Err(OllamaError::ModelNotFound)
        );
        assert_eq!(
            parse_pull_event(br#"{"status":"downloading","completed":3}"#),
            Err(OllamaError::InvalidResponse)
        );
        assert_eq!(
            parse_pull_event(b"{not json"),
            Err(OllamaError::InvalidResponse)
        );
        assert_eq!(
            parse_pull_event(br#"{"completed":1,"total":2}"#),
            Err(OllamaError::InvalidResponse)
        );
        assert_eq!(
            parse_pull_event(br#"{"status":"downloading","completed":3,"total":2}"#),
            Err(OllamaError::InvalidResponse)
        );
    }

    #[test]
    fn validates_registry_model_names_without_accepting_paths_or_options() {
        assert!(valid_model_name("llama3.2:latest"));
        assert!(valid_model_name("namespace/model_name:tag-1"));
        assert!(!valid_model_name(""));
        assert!(!valid_model_name(" ../model"));
        assert!(!valid_model_name("model;rm"));
        assert!(!valid_model_name("model:"));
        assert!(!valid_model_name("model:latest:other"));
        assert!(!valid_model_name("namespace//model"));
    }

    #[test]
    fn model_management_requests_match_ollama_api_shapes() {
        let pull = serde_json::to_value(PullRequest {
            name: "llama3.2:latest",
            stream: true,
        })
        .unwrap();
        assert_eq!(pull["name"], "llama3.2:latest");
        assert_eq!(pull["stream"], true);

        let delete = serde_json::to_value(ModelRequest {
            name: "llama3.2:latest",
        })
        .unwrap();
        assert_eq!(delete["name"], "llama3.2:latest");
    }

    #[test]
    fn parses_stream_content_and_completion_chunks() {
        let chunk = parse_stream_chunk(
            br#"{"message":{"role":"assistant","content":"Hello"},"done":false}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(chunk.content.as_deref(), Some("Hello"));
        assert!(!chunk.thinking_activity);
        assert!(!chunk.done);

        let final_chunk = parse_stream_chunk(br#"{"done":true}"#).unwrap().unwrap();
        assert!(final_chunk.content.is_none());
        assert!(!final_chunk.thinking_activity);
        assert!(final_chunk.done);
        assert!(parse_stream_chunk(b" \r\n").unwrap().is_none());
    }

    #[test]
    fn separates_thinking_activity_from_user_facing_answer_content() {
        let thinking = parse_stream_chunk(
            br#"{"message":{"role":"assistant","thinking":"private reasoning","content":""},"done":false}"#,
        )
        .unwrap()
        .unwrap();
        assert!(thinking.content.is_none());
        assert!(thinking.thinking_activity);

        let answer = parse_stream_chunk(
            br#"{"message":{"role":"assistant","thinking":"more private reasoning","content":"The answer."},"done":false}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(answer.content.as_deref(), Some("The answer."));
        assert!(answer.thinking_activity);
    }

    #[test]
    fn detects_thinking_only_from_reported_model_capabilities() {
        assert!(
            parse_model_capabilities(
                br#"{"capabilities":["completion","tools","thinking","vision"]}"#
            )
            .unwrap()
            .contains(&"thinking".into())
        );
        assert!(
            !parse_model_capabilities(br#"{"capabilities":["completion","tools"]}"#)
                .unwrap()
                .contains(&"vision".into())
        );
        assert_eq!(
            parse_model_capabilities(b"not json"),
            Err(OllamaError::InvalidResponse)
        );
    }

    #[test]
    fn rejects_malformed_or_incomplete_stream_chunks() {
        assert_eq!(
            parse_stream_chunk(b"{not json").unwrap_err(),
            OllamaError::InvalidResponse
        );
        assert_eq!(
            parse_stream_chunk(br#"{"done":false}"#).unwrap_err(),
            OllamaError::InvalidResponse
        );
        assert_eq!(
            parse_stream_chunk(br#"{"error":"model missing not found"}"#).unwrap_err(),
            OllamaError::ModelNotFound
        );
    }

    #[test]
    fn maps_http_errors_without_exposing_server_text_to_ui() {
        assert_eq!(
            parse_http_error(
                StatusCode::NOT_FOUND,
                br#"{"error":"model 'missing:latest' not found"}"#,
                "/api/chat",
            ),
            OllamaError::ModelNotFound
        );
        assert_eq!(
            parse_http_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                br#"{"error":"runner failed"}"#,
                "/api/chat",
            ),
            OllamaError::HttpFailure(500)
        );
        assert!(
            OllamaError::ModelNotFound
                .user_message()
                .contains("Refresh the model list")
        );
    }

    #[test]
    fn request_failure_categories_have_distinct_user_messages() {
        assert_ne!(
            OllamaError::Unavailable.user_message(),
            OllamaError::RequestTimeout.user_message()
        );
        assert_ne!(
            OllamaError::RequestTimeout.user_message(),
            OllamaError::StreamInterrupted.user_message()
        );
        assert_ne!(
            OllamaError::TransportFailure.user_message(),
            OllamaError::InvalidResponse.user_message()
        );
    }

    #[test]
    fn chat_request_uses_ollama_streaming_message_format() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "Hello".into(),
            images: Vec::new(),
        }];
        let body = serde_json::to_value(ChatRequest {
            model: "qwen3:4b",
            messages: &messages,
            stream: true,
            think: None,
        })
        .unwrap();

        assert_eq!(body["model"], "qwen3:4b");
        assert_eq!(body["stream"], true);
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "Hello");
        assert!(body.get("think").is_none());
    }

    #[test]
    fn deep_think_request_uses_ollamas_supported_think_flag() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "Think carefully".into(),
            images: Vec::new(),
        }];
        let body = serde_json::to_value(ChatRequest {
            model: "qwen3:4b",
            messages: &messages,
            stream: true,
            think: Some(true),
        })
        .unwrap();
        assert_eq!(body["model"], "qwen3:4b");
        assert_eq!(body["think"], true);
        assert!(body["messages"][0].get("images").is_none());
    }

    #[test]
    fn image_payloads_are_base64_and_serialized_using_ollama_chat_shape() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "Describe this".into(),
            images: vec![encode_image_payload(b"test image")],
        }];
        let body = serde_json::to_value(ChatRequest {
            model: "vision-model:latest",
            messages: &messages,
            stream: true,
            think: None,
        })
        .unwrap();
        assert_eq!(body["messages"][0]["images"][0], "dGVzdCBpbWFnZQ==");
        assert_eq!(encode_image_payload(b"test image"), "dGVzdCBpbWFnZQ==");
    }
}
