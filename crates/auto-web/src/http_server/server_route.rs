//! HTTP route matching and request id helpers (legacy VM route tables retired in PLAN-1317).
use super::*;

pub use auto_host_runtime::host_runtime::http_service_messages::{ApiParamSig, HttpRoute};

#[derive(Debug, Clone)]
pub struct RouteMatch {
    pub fn_name: String,
    pub path_params: Vec<(String, String)>,
    pub query_params: Vec<(String, String)>,
}

pub fn upload_route_lookup(_method: &str, _path: &str) -> bool {
    false
}

pub fn match_route(routes: &[HttpRoute], method: &str, path: &str) -> Option<RouteMatch> {
    let (path_only, query_string) = match path.split_once('?') {
        Some((p, q)) => (p, q),
        None => (path, ""),
    };

    let query_params: Vec<(String, String)> = if query_string.is_empty() {
        Vec::new()
    } else {
        query_string
            .split('&')
            .filter_map(|pair| {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                Some((url_decode(k), url_decode(v)))
            })
            .collect()
    };

    for route in routes {
        if !route.method.eq_ignore_ascii_case(method) {
            continue;
        }
        let route_segments: Vec<&str> = route.path.split('/').collect();
        let path_segments: Vec<&str> = path_only.split('/').collect();
        let catch_all = route_segments
            .last()
            .map_or(false, |s| *s == "*" || s.starts_with('*'));
        if catch_all {
            if path_segments.len() < route_segments.len() - 1 {
                continue;
            }
        } else if route_segments.len() != path_segments.len() {
            continue;
        }
        let mut params = Vec::new();
        let mut matched = true;
        for (i, rs) in route_segments.iter().enumerate() {
            if let Some(param_name) = rs.strip_prefix(':') {
                let Some(ps) = path_segments.get(i) else {
                    matched = false;
                    break;
                };
                let decoded = url_decode(ps);
                if let Some(wild_name) = param_name.strip_prefix('*') {
                    params.push((wild_name.to_string(), decoded));
                } else {
                    params.push((param_name.to_string(), decoded));
                }
            } else if *rs == "*" || rs.starts_with('*') {
                let wild_name = rs.strip_prefix('*').unwrap_or("");
                let rest: Vec<&str> = path_segments[i.min(path_segments.len())..].to_vec();
                let decoded = url_decode(&rest.join("/"));
                if !wild_name.is_empty() {
                    params.push((wild_name.to_string(), decoded));
                }
                break;
            } else if path_segments.get(i) != Some(rs) {
                matched = false;
                break;
            }
        }
        if matched {
            return Some(RouteMatch {
                fn_name: route.fn_name.clone(),
                path_params: params,
                query_params,
            });
        }
    }
    None
}

pub(super) fn cors_origin() -> String {
    std::env::var("AUTO_CORS_ORIGIN").unwrap_or_else(|_| "*".to_string())
}

pub(super) fn gen_request_id() -> String {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let n = REQ_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    format!("req-{:x}-{:x}", now_ms, n)
}

pub(super) fn url_decode(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            let hex: String = chars.by_ref().take(2).collect();
            if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                result.push(byte as char);
            }
        } else if c == '+' {
            result.push(' ');
        } else {
            result.push(c);
        }
    }
    result
}
