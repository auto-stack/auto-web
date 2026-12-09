//! HTTP request scope lifecycle and permit accounting.
use super::*;

#[allow(dead_code)]
pub struct RequestScope {
    pub id: u64,
    pub conn_id: u64,
    pub server_gen: u64,
    pub state: std::sync::atomic::AtomicU8,
    pub deadline: std::sync::RwLock<std::time::Instant>,
    pub permit: std::sync::Mutex<Option<tokio::sync::OwnedSemaphorePermit>>,
    pub cancel_notify: tokio::sync::Notify,
    pub started_at: std::time::Instant,
    pub event: std::sync::Mutex<Option<crate::http_service_observability::PendingRequestEvent>>,
    pub deadline_tx: tokio::sync::watch::Sender<std::time::Instant>,
}

impl RequestScope {
    pub(crate) fn terminal(&self) -> bool {
        matches!(
            self.state.load(std::sync::atomic::Ordering::SeqCst),
            SCOPE_DONE | SCOPE_CANCELLED
        )
    }
}

pub(super) fn life_permits() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    LIFE_PERMITS.get_or_init(|| {
        let cap = super::super::http_transport::TransportConfig::from_env().queue_capacity;
        std::sync::Arc::new(tokio::sync::Semaphore::new(cap))
    })
}

pub fn create_scope(
    conn_id: u64,
    deadline: std::time::Instant,
    server_gen: u64,
) -> Option<std::sync::Arc<RequestScope>> {
    create_scope_with_permits(conn_id, deadline, server_gen, life_permits())
}

pub(crate) fn create_scope_with_permits(
    conn_id: u64,
    deadline: std::time::Instant,
    server_gen: u64,
    permits: &std::sync::Arc<tokio::sync::Semaphore>,
) -> Option<std::sync::Arc<RequestScope>> {
    let Ok(permit) = permits.clone().try_acquire_owned() else {
        return None;
    };
    let id = SCOPE_ID_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (deadline_tx, _deadline_rx) = tokio::sync::watch::channel(deadline);
    let deadline = std::sync::RwLock::new(deadline);
    let scope = std::sync::Arc::new(RequestScope {
        id,
        conn_id,
        server_gen,
        state: std::sync::atomic::AtomicU8::new(SCOPE_QUEUED),
        deadline,
        permit: std::sync::Mutex::new(Some(permit)),
        cancel_notify: tokio::sync::Notify::new(),
        started_at: std::time::Instant::now(),
        event: std::sync::Mutex::new(None),
        deadline_tx,
    });
    if let Ok(mut map) = REQUEST_SCOPES.lock() {
        map.insert(id, scope.clone());
    }
    Some(scope)
}

fn scope_transition(scope: &RequestScope, to: u8) {
    let current = scope.state.load(std::sync::atomic::Ordering::SeqCst);
    if current < SCOPE_DONE {
        scope.state.store(to, std::sync::atomic::Ordering::SeqCst);
    }
}

pub(super) fn finalize_scope(scope: &RequestScope, to: u8) {
    scope_transition(scope, to);
    scope.permit.lock().unwrap().take();
    if let Ok(mut map) = REQUEST_SCOPES.lock() {
        map.remove(&scope.id);
    }
    scope.cancel_notify.notify_waiters();
    if let Ok(mut slot) = scope.event.lock() {
        if let Some(ev) = slot.take() {
            if to == SCOPE_CANCELLED {
                ev.cancel();
            } else {
                ev.complete();
            }
        }
    }
}

pub fn cancel_scope(scope: &RequestScope) -> bool {
    if scope.terminal() {
        return false;
    }
    finalize_scope(scope, SCOPE_CANCELLED);
    true
}

pub(crate) fn complete_scope(scope: &RequestScope) {
    finalize_scope(scope, SCOPE_DONE);
}

pub(crate) fn cancel_scopes_for_conn(conn_id: u64) {
    let scopes: Vec<std::sync::Arc<RequestScope>> = match REQUEST_SCOPES.lock() {
        Ok(map) => map
            .values()
            .filter(|s| s.conn_id == conn_id)
            .cloned()
            .collect(),
        Err(_) => return,
    };
    for s in scopes {
        cancel_scope(&s);
    }
}

pub fn scope_usable(scope: &RequestScope) -> bool {
    if scope.terminal() {
        return false;
    }
    std::time::Instant::now() <= *scope.deadline.read().unwrap()
}

pub fn live_scope_count() -> usize {
    REQUEST_SCOPES.lock().map(|m| m.len()).unwrap_or(0)
}
