//! The JSON representation of the Console's shared read handlers.
use anyhow::Result;
use axum::body::to_bytes;
use axum::http::StatusCode;
use axum::http::header;
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Serialize;

pub(super) fn is_path(path: &str) -> bool {
    path == "/api/v1" || path.starts_with("/api/v1/")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Html,
    Json,
}

impl Format {
    /// Fleet clients call the selected machine directly. Keeping the API local
    /// prevents a caller's token from borrowing this Console's Fleet scopes.
    pub fn owning_machine(self, query: &Option<String>) -> Option<Response> {
        (self == Self::Json && !super::machine_is_local(query)).then(|| {
            error(
                StatusCode::BAD_REQUEST,
                "Call the owning machine's API directly for remote details.",
            )
        })
    }

    /// HTML links name configured Fleet entries; local links omit the name.
    /// API details always stay local, including an explicit local hostname.
    pub fn fleet_machine(self, query: &Option<String>) -> String {
        match self {
            Self::Html => super::query_value(query, "machine"),
            Self::Json => String::new(),
        }
    }

    pub fn render<T: Serialize>(
        self,
        value: T,
        html: impl FnOnce(T) -> Result<String>,
    ) -> Result<Response> {
        Ok(match self {
            Self::Json => axum::Json(serde_json::to_value(value)?).into_response(),
            Self::Html => Html(html(value)?).into_response(),
        })
    }
}

/// An action the Console began but could not confirm, such as a start whose
/// process has no Command record yet. It may still take effect.
#[derive(Debug)]
pub(super) struct Unconfirmed(pub String);

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unconfirmed {}

/// A refused JSON action is 422. An Unconfirmed one is 504, so a client can
/// tell "nothing happened" from "check before retrying" without reading prose.
fn action_error(failure: anyhow::Error) -> Response {
    let status = if failure.is::<Unconfirmed>() {
        StatusCode::GATEWAY_TIMEOUT
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    error(status, failure)
}

pub(super) fn error(status: StatusCode, message: impl ToString) -> Response {
    (
        status,
        axum::Json(serde_json::json!({"error": message.to_string()})),
    )
        .into_response()
}

/// Selecting a Security run opens details even when the selected Session has
/// an ordinary kind (for example a dispatched fix's implementation Session).
pub(super) fn security_command(config: &crate::config::UserConfig, command: &str) -> Result<bool> {
    if command.is_empty() {
        return Ok(false);
    }
    crate::logs::stop::security_details(config, command)
}

/// Extractor and routing refusals occur before a read handler can format them.
pub(super) async fn json_errors(response: Response) -> Response {
    if !(response.status().is_client_error() || response.status().is_server_error())
        || response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value == "application/json")
    {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let message = match to_bytes(body, 16 * 1024).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => "Can't read this API error; check the Console's stderr.".into(),
    };
    let (json, body) = error(parts.status, message).into_parts();
    parts.headers.remove(header::CONTENT_TYPE);
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.extend(json.headers);
    Response::from_parts(parts, body)
}

pub(super) async fn read(
    format: Format,
    work: impl FnOnce() -> Result<Response> + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(response)) => response,
        Ok(Err(failure)) if failure.is::<super::fleet::read::Refusal>() => {
            let refusal = failure.downcast::<super::fleet::read::Refusal>().unwrap();
            if format == Format::Json {
                error(refusal.status, &refusal.message)
            } else {
                (refusal.status, Html(format!(
                    "<p role=\"status\">{}</p><p><a href=\"{}\">Open the owning Console</a></p>",
                    super::filters::escaped(&refusal.message),
                    super::filters::escaped(&refusal.address)
                ))).into_response()
            }
        }
        Ok(Err(failure)) if format == Format::Json => {
            error(StatusCode::UNPROCESSABLE_ENTITY, failure)
        }
        Err(failure) if format == Format::Json => {
            eprintln!("thirdshift Console: API read failed: {failure}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Can't read this view; check the Console's stderr.",
            )
        }
        Ok(Err(failure)) => super::page(Ok(Err(failure))),
        Err(failure) => super::page(Err(failure)),
    }
}

/// Page actions keep their redirects; API actions return the shared CLI value.
pub(super) async fn action<T: Serialize + Send + 'static>(
    format: Format,
    location: &str,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Response {
    let result = tokio::task::spawn_blocking(work).await;
    match result {
        Ok(Ok(value)) if format == Format::Json => axum::Json(value).into_response(),
        Ok(Ok(_)) => Redirect::to(location).into_response(),
        Ok(Err(failure)) if format == Format::Json => action_error(failure),
        Ok(Err(failure)) => (StatusCode::BAD_REQUEST, failure.to_string()).into_response(),
        Err(failure) => {
            eprintln!("thirdshift Console: action failed: {failure}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "Console action failed.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconfirmed_actions_are_gateway_timeouts_and_refusals_stay_unprocessable() {
        let unconfirmed = action_error(Unconfirmed("may still start".into()).into());
        assert_eq!(unconfirmed.status(), StatusCode::GATEWAY_TIMEOUT);
        let refused = action_error(anyhow::anyhow!("exited before a Command record"));
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn a_fleet_start_whose_answer_is_lost_mid_body_is_uncertain() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0; 8192];
            let _ = stream.read(&mut buffer);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 64\r\n\r\n{\"version\":1,",
            );
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let response = runtime.block_on(read(Format::Json, move || {
            let remote = super::super::fleet::read::Remote::for_render_test("owner", &address);
            Ok(axum::Json(remote.post_json("/runs", &serde_json::json!({}))?).into_response())
        }));
        assert!(response.status().is_server_error(), "{}", response.status());
    }
}
