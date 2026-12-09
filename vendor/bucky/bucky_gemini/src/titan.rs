//! Titan upload requests, using Gemini's TLS, TOFU, and response format.

use std::path::Path;

use common::RequestError;
use url::Url;

use crate::{protocol, request::make_secure_request};

/// Upload bytes to a Titan URL and return its Gemini-format response.
///
/// The request line contains the target URL, body size, optional MIME type,
/// and optional authentication token. Titan shares Gemini's port and TLS
/// trust store.
pub fn upload(
    url: &Url,
    body: &[u8],
    mime: &str,
    token: Option<&str>,
    known_hosts: &Path,
    cert_dir: Option<&Path>,
) -> Result<protocol::Response, RequestError> {
    if url.scheme() != "titan" {
        return Err(RequestError::UnknownScheme(url.scheme().to_string()));
    }

    let request_line = request_line(url, body.len(), mime, token)?;
    make_secure_request(url, &request_line, body, known_hosts, cert_dir)
}

fn request_line(
    url: &Url,
    size: usize,
    mime: &str,
    token: Option<&str>,
) -> Result<String, RequestError> {
    if mime.chars().any(char::is_control) || mime.contains(';') {
        return Err(RequestError::InvalidRequestParameter(String::from(
            "Titan MIME type",
        )));
    }

    // Titan parameters belong to the path portion of the request URL. Keep a
    // normal URL query after them (as specified by Titan), and never send a
    // fragment because fragments are client-side only.
    let query = url.query().map(str::to_owned);
    let mut target = url.clone();
    target.set_query(None);
    target.set_fragment(None);

    let mut line = format!("{target};size={size}");
    if !mime.is_empty() {
        line.push_str(";mime=");
        line.push_str(mime);
    }
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        // A token is a URL parameter value. Escape reserved characters so it
        // cannot add Titan parameters or inject a second request line.
        line.push_str(";token=");
        line.push_str(&urlencoding::encode(token));
    }
    if let Some(query) = query {
        line.push('?');
        line.push_str(&query);
    }
    line.push_str("\r\n");
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titan_parameters_precede_the_query_and_fragment_is_omitted() {
        let url = Url::parse("titan://example.org/raw/page?username=Alex#preview").unwrap();
        assert_eq!(
            request_line(&url, 10, "text/plain", Some("hello")).unwrap(),
            "titan://example.org/raw/page;size=10;mime=text/plain;token=hello?username=Alex\r\n"
        );
    }

    #[test]
    fn titan_upload_keeps_the_existing_path_parameters() {
        let url = Url::parse("titan://example.org/index.gmi;edit").unwrap();
        assert_eq!(
            request_line(&url, 3, "text/gemini", None).unwrap(),
            "titan://example.org/index.gmi;edit;size=3;mime=text/gemini\r\n"
        );
    }
}
