//! HTTP server message models.
use super::*;

pub(crate) fn cors_json_headers(request_id: &str) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    headers.extend(cors_header_pairs());
    headers.push(("X-Request-Id".to_string(), request_id.to_string()));
    headers
}
