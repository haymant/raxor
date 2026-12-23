//! Canonical Petri-net workflow: schema, reducer, deterministic-node
//! execution, effect ledger, leases with fencing. Semantic execution stays
//! in the ACP agent; this crate records it. Deterministic transitions run
//! here (in-process worker locally, stateless handler when hosted).
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeClass {
    Deterministic,
    Semantic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinPolicy {
    All,
    Any,
    Quorum,
    BestEffort,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    FailFast,
    WaitForAll,
    ContinueWithErrors,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Place {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transition {
    pub id: String,
    pub name: String,
    pub class: NodeClass,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    #[serde(default = "default_join")]
    pub join: JoinPolicy,
    #[serde(default = "default_failure")]
    pub failure: FailurePolicy,
    #[serde(default)]
    pub max_attempts: u32,
}
fn default_join() -> JoinPolicy {
    JoinPolicy::All
}
fn default_failure() -> FailurePolicy {
    FailurePolicy::WaitForAll
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenStatus {
    Active,
    Waiting,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Token {
    pub id: String,
    pub place_id: String,
    pub status: TokenStatus,
    pub parent_token_id: Option<String>,
    pub payload: serde_json::Value,
    pub attempt: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowNet {
    pub id: String,
    pub revision: i64,
    pub places: Vec<Place>,
    pub transitions: Vec<Transition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowState {
    pub net: WorkflowNet,
    pub tokens: Vec<Token>,
    pub cancelled: bool,
    pub sequence: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowEvent {
    TokenCreated {
        token_id: String,
        place_id: String,
    },
    TransitionFired {
        transition_id: String,
        consumed: Vec<String>,
        produced: Vec<String>,
    },
    TokenFailed {
        token_id: String,
        error: String,
    },
    TokenRetried {
        token_id: String,
        attempt: u32,
        backoff_ms: u64,
    },
    WorkflowCancelled,
    EffectRecorded {
        idempotency_key: String,
    },
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum WorkflowError {
    #[error("workflow cancelled")]
    Cancelled,
    #[error("transition {0} not enabled")]
    NotEnabled(String),
    #[error("unknown transition {0}")]
    UnknownTransition(String),
    #[error("fencing epoch stale: lease {lease} < current {current}")]
    StaleFence { lease: i64, current: i64 },
    #[error("lease held by {0}")]
    LeaseHeld(String),
}

/// Quorum = ceil(n/2), deterministic tie-break by input order.
pub fn quorum_needed(n: usize) -> usize {
    n.div_ceil(2)
}

impl WorkflowState {
    pub fn new(net: WorkflowNet) -> Self {
        Self {
            net,
            tokens: Vec::new(),
            cancelled: false,
            sequence: 0,
        }
    }
    pub fn add_token(&mut self, token: Token) -> WorkflowEvent {
        let ev = WorkflowEvent::TokenCreated {
            token_id: token.id.clone(),
            place_id: token.place_id.clone(),
        };
        self.tokens.push(token);
        self.sequence += 1;
        ev
    }
    fn active_at(&self, place_id: &str) -> usize {
        self.tokens
            .iter()
            .filter(|t| t.place_id == place_id && t.status == TokenStatus::Active)
            .count()
    }
    pub fn enabled(&self, transition_id: &str) -> bool {
        let Some(tr) = self.net.transitions.iter().find(|t| t.id == transition_id) else {
            return false;
        };
        if self.cancelled {
            return false;
        }
        let present = tr.inputs.iter().filter(|p| self.active_at(p) > 0).count();
        let failed = tr
            .inputs
            .iter()
            .filter(|p| {
                self.tokens
                    .iter()
                    .any(|t| &t.place_id == *p && t.status == TokenStatus::Failed)
            })
            .count();
        match tr.join {
            JoinPolicy::All => present == tr.inputs.len(),
            JoinPolicy::Any => present >= 1,
            JoinPolicy::Quorum => present >= quorum_needed(tr.inputs.len()),
            JoinPolicy::BestEffort => present >= 1 && present + failed == tr.inputs.len(),
        }
    }
    /// Fire: consume one token per satisfied input (fan-in/merge), produce
    /// one child per output (fan-out) with parent provenance.
    pub fn fire(
        &mut self,
        transition_id: &str,
        new_token_ids: &[String],
    ) -> Result<WorkflowEvent, WorkflowError> {
        if self.cancelled {
            return Err(WorkflowError::Cancelled);
        }
        let tr = self
            .net
            .transitions
            .iter()
            .find(|t| t.id == transition_id)
            .cloned()
            .ok_or_else(|| WorkflowError::UnknownTransition(transition_id.into()))?;
        if !self.enabled(transition_id) {
            return Err(WorkflowError::NotEnabled(transition_id.into()));
        }
        let mut consumed = Vec::new();
        let mut payloads = Vec::new();
        for input in &tr.inputs {
            if let Some(tok) = self
                .tokens
                .iter_mut()
                .find(|t| &t.place_id == input && t.status == TokenStatus::Active)
            {
                tok.status = TokenStatus::Done;
                consumed.push(tok.id.clone());
                payloads.push(tok.payload.clone());
            }
        }
        let merged = if payloads.len() == 1 {
            payloads.into_iter().next().unwrap()
        } else {
            serde_json::json!({ "inputs": payloads })
        };
        let mut produced = Vec::new();
        for (i, output) in tr.outputs.iter().enumerate() {
            let id = new_token_ids
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("{}-out-{i}", tr.id));
            produced.push(id.clone());
            self.tokens.push(Token {
                id,
                place_id: output.clone(),
                status: TokenStatus::Active,
                parent_token_id: consumed.first().cloned(),
                payload: merged.clone(),
                attempt: 0,
            });
        }
        self.sequence += 1;
        Ok(WorkflowEvent::TransitionFired {
            transition_id: tr.id,
            consumed,
            produced,
        })
    }
    pub fn fail_token(&mut self, token_id: &str, error: &str) -> WorkflowEvent {
        if let Some(t) = self.tokens.iter_mut().find(|t| t.id == token_id) {
            t.status = TokenStatus::Failed;
        }
        self.sequence += 1;
        WorkflowEvent::TokenFailed {
            token_id: token_id.into(),
            error: error.into(),
        }
    }
    pub fn retry_token(&mut self, token_id: &str, max_attempts: u32) -> Option<WorkflowEvent> {
        let t = self.tokens.iter_mut().find(|t| t.id == token_id)?;
        if t.attempt + 1 >= max_attempts.max(1) {
            t.status = TokenStatus::Failed;
            return None;
        }
        t.attempt += 1;
        t.status = TokenStatus::Active;
        let backoff = backoff_ms(t.attempt, token_id);
        let attempt = t.attempt;
        self.sequence += 1;
        Some(WorkflowEvent::TokenRetried {
            token_id: token_id.into(),
            attempt,
            backoff_ms: backoff,
        })
    }
    pub fn cancel(&mut self) -> WorkflowEvent {
        self.cancelled = true;
        for t in &mut self.tokens {
            if matches!(t.status, TokenStatus::Active | TokenStatus::Waiting) {
                t.status = TokenStatus::Cancelled;
            }
        }
        self.sequence += 1;
        WorkflowEvent::WorkflowCancelled
    }
}

/// 250ms doubling, 30s cap, deterministic jitter from seed hash.
pub fn backoff_ms(attempt: u32, seed: &str) -> u64 {
    let base = (250u64 << attempt.min(7)).min(30_000);
    let hash: u64 = seed
        .bytes()
        .fold(0u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64));
    base + (hash % 250)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Effect {
    pub idempotency_key: String,
    pub kind: String,
    pub payload: serde_json::Value,
    pub fencing_epoch: i64,
}
#[derive(Debug, Default)]
pub struct EffectLedger {
    effects: HashMap<String, Effect>,
}
impl EffectLedger {
    /// Exactly once per idempotency key; replay returns false (no-op).
    pub fn record(&mut self, effect: Effect) -> bool {
        if self.effects.contains_key(&effect.idempotency_key) {
            return false;
        }
        self.effects.insert(effect.idempotency_key.clone(), effect);
        true
    }
    pub fn get(&self, key: &str) -> Option<&Effect> {
        self.effects.get(key)
    }
    pub fn len(&self) -> usize {
        self.effects.len()
    }
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lease {
    pub resource_id: String,
    pub holder: String,
    pub fencing_epoch: i64,
    pub expires_at_unix: i64,
}
#[derive(Debug, Default)]
pub struct LeaseManager {
    leases: HashMap<String, Lease>,
    epoch: i64,
}
impl LeaseManager {
    pub fn acquire(
        &mut self,
        resource_id: &str,
        holder: &str,
        now_unix: i64,
        ttl_secs: i64,
    ) -> Result<Lease, WorkflowError> {
        if let Some(existing) = self.leases.get(resource_id) {
            if existing.expires_at_unix > now_unix && existing.holder != holder {
                return Err(WorkflowError::LeaseHeld(existing.holder.clone()));
            }
        }
        self.epoch += 1;
        let lease = Lease {
            resource_id: resource_id.into(),
            holder: holder.into(),
            fencing_epoch: self.epoch,
            expires_at_unix: now_unix + ttl_secs,
        };
        self.leases.insert(resource_id.into(), lease.clone());
        Ok(lease)
    }
    pub fn heartbeat(
        &mut self,
        lease: &Lease,
        now_unix: i64,
        ttl_secs: i64,
    ) -> Result<Lease, WorkflowError> {
        let current = self
            .leases
            .get(&lease.resource_id)
            .ok_or_else(|| WorkflowError::LeaseHeld("none".into()))?;
        if current.fencing_epoch != lease.fencing_epoch {
            return Err(WorkflowError::StaleFence {
                lease: lease.fencing_epoch,
                current: current.fencing_epoch,
            });
        }
        let renewed = Lease {
            expires_at_unix: now_unix + ttl_secs,
            ..lease.clone()
        };
        self.leases
            .insert(lease.resource_id.clone(), renewed.clone());
        Ok(renewed)
    }
    pub fn check_fence(&self, resource_id: &str, epoch: i64) -> Result<(), WorkflowError> {
        if let Some(current) = self.leases.get(resource_id) {
            if epoch < current.fencing_epoch {
                return Err(WorkflowError::StaleFence {
                    lease: epoch,
                    current: current.fencing_epoch,
                });
            }
        }
        Ok(())
    }
}

pub trait Clock {
    fn now_unix(&self) -> i64;
}
pub struct SystemClock;
impl Clock for SystemClock {
    fn now_unix(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }
}
pub trait WorkflowStore {
    fn load(&self, workflow_id: &str) -> Option<WorkflowState>;
    fn save(&mut self, state: &WorkflowState);
}
#[derive(Default)]
pub struct InMemoryStore {
    states: HashMap<String, WorkflowState>,
}
impl WorkflowStore for InMemoryStore {
    fn load(&self, workflow_id: &str) -> Option<WorkflowState> {
        self.states.get(workflow_id).cloned()
    }
    fn save(&mut self, state: &WorkflowState) {
        self.states.insert(state.net.id.clone(), state.clone());
    }
}

/// Hosted stateless deterministic handler; semantic transitions refused.
pub fn handle_deterministic(
    transition: &Transition,
    inputs: &[serde_json::Value],
) -> Result<serde_json::Value, WorkflowError> {
    if transition.class != NodeClass::Deterministic {
        return Err(WorkflowError::NotEnabled(format!(
            "{} is semantic; executed by ACP agent",
            transition.id
        )));
    }
    Ok(serde_json::json!({ "transition": transition.id, "inputs": inputs }))
}

/// In-process worker step: fire each enabled deterministic transition once.
pub fn worker_step(state: &mut WorkflowState, id_prefix: &str) -> Vec<WorkflowEvent> {
    let ids: Vec<String> = state
        .net
        .transitions
        .iter()
        .filter(|t| t.class == NodeClass::Deterministic)
        .map(|t| t.id.clone())
        .collect();
    let mut events = Vec::new();
    for id in ids {
        if state.enabled(&id) {
            let new_ids: Vec<String> = (0..8)
                .map(|i| format!("{id_prefix}-{}-{i}", state.sequence))
                .collect();
            if let Ok(ev) = state.fire(&id, &new_ids) {
                events.push(ev);
            }
        }
    }
    events
}

/// Projection net for an ACP run.
pub fn run_projection_net(workflow_id: &str) -> WorkflowNet {
    let place = |id: &str| Place {
        id: id.into(),
        name: id.into(),
    };
    let tr = |id: &str, class: NodeClass, inputs: &[&str], outputs: &[&str]| Transition {
        id: id.into(),
        name: id.into(),
        class,
        inputs: inputs.iter().map(|s| s.to_string()).collect(),
        outputs: outputs.iter().map(|s| s.to_string()).collect(),
        join: JoinPolicy::All,
        failure: FailurePolicy::WaitForAll,
        max_attempts: 3,
    };
    WorkflowNet {
        id: workflow_id.into(),
        revision: 1,
        places: [
            "input",
            "running",
            "waiting_approval",
            "done",
            "failed",
            "cancelled",
        ]
        .iter()
        .map(|p| place(p))
        .collect(),
        transitions: vec![
            tr("prompt", NodeClass::Semantic, &["input"], &["running"]),
            tr(
                "approval",
                NodeClass::Deterministic,
                &["running"],
                &["waiting_approval"],
            ),
            tr("complete", NodeClass::Semantic, &["running"], &["done"]),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn net(join: JoinPolicy) -> WorkflowNet {
        WorkflowNet {
            id: "w1".into(),
            revision: 1,
            places: ["a", "b", "c", "out"]
                .iter()
                .map(|p| Place {
                    id: p.to_string(),
                    name: p.to_string(),
                })
                .collect(),
            transitions: vec![Transition {
                id: "join".into(),
                name: "join".into(),
                class: NodeClass::Deterministic,
                inputs: vec!["a".into(), "b".into(), "c".into()],
                outputs: vec!["out".into()],
                join,
                failure: FailurePolicy::WaitForAll,
                max_attempts: 3,
            }],
        }
    }
    fn tok(id: &str, place: &str) -> Token {
        Token {
            id: id.into(),
            place_id: place.into(),
            status: TokenStatus::Active,
            parent_token_id: None,
            payload: serde_json::json!({"from": place}),
            attempt: 0,
        }
    }
    #[test]
    fn join_policies() {
        let mut s = WorkflowState::new(net(JoinPolicy::All));
        s.add_token(tok("t1", "a"));
        assert!(!s.enabled("join"));
        s.add_token(tok("t2", "b"));
        s.add_token(tok("t3", "c"));
        assert!(s.enabled("join"));
        s.fire("join", &["t-out".into()]).unwrap();
        assert_eq!(s.tokens.iter().filter(|t| t.place_id == "out").count(), 1);

        let mut s = WorkflowState::new(net(JoinPolicy::Quorum));
        s.add_token(tok("t1", "a"));
        assert!(!s.enabled("join"));
        s.add_token(tok("t2", "b"));
        assert!(s.enabled("join"));

        let mut s = WorkflowState::new(net(JoinPolicy::Any));
        s.add_token(tok("t1", "b"));
        assert!(s.enabled("join"));

        let mut s = WorkflowState::new(net(JoinPolicy::BestEffort));
        s.add_token(tok("t1", "a"));
        assert!(!s.enabled("join"));
        s.add_token(tok("t2", "b"));
        s.fail_token("t2", "boom");
        s.add_token(tok("t3", "c"));
        s.fail_token("t3", "boom");
        assert!(s.enabled("join"));
    }
    #[test]
    fn fan_out_and_cancel() {
        let mut n = net(JoinPolicy::Any);
        n.transitions[0].outputs = vec!["out".into(), "b".into()];
        let mut s = WorkflowState::new(n);
        s.add_token(tok("t1", "a"));
        s.fire("join", &["o1".into(), "o2".into()]).unwrap();
        assert_eq!(
            s.tokens
                .iter()
                .filter(|t| t.status == TokenStatus::Active)
                .count(),
            2
        );
        s.cancel();
        assert!(s.tokens.iter().all(|t| t.status != TokenStatus::Active));
        assert_eq!(s.fire("join", &[]), Err(WorkflowError::Cancelled));
    }
    #[test]
    fn effect_idempotency_and_lease_fencing() {
        let mut ledger = EffectLedger::default();
        let e = Effect {
            idempotency_key: "k1".into(),
            kind: "tool".into(),
            payload: serde_json::json!({}),
            fencing_epoch: 1,
        };
        assert!(ledger.record(e.clone()));
        assert!(!ledger.record(e));
        assert_eq!(ledger.len(), 1);

        let mut leases = LeaseManager::default();
        let l1 = leases.acquire("w1", "worker-a", 100, 10).unwrap();
        assert!(leases.acquire("w1", "worker-b", 105, 10).is_err());
        let l2 = leases.acquire("w1", "worker-b", 111, 10).unwrap();
        assert!(l2.fencing_epoch > l1.fencing_epoch);
        assert!(leases.check_fence("w1", l1.fencing_epoch).is_err());
        assert!(leases.heartbeat(&l1, 112, 10).is_err());
        assert!(leases.heartbeat(&l2, 112, 10).is_ok());
    }
    #[test]
    fn retry_backoff_and_worker() {
        assert!(backoff_ms(3, "tok") > backoff_ms(1, "tok"));
        assert!(backoff_ms(20, "tok") <= 30_250);
        let mut s = WorkflowState::new(net(JoinPolicy::All));
        s.add_token(tok("t1", "a"));
        s.add_token(tok("t2", "b"));
        s.add_token(tok("t3", "c"));
        assert_eq!(worker_step(&mut s, "w").len(), 1);
        let sem = Transition {
            id: "s".into(),
            name: "s".into(),
            class: NodeClass::Semantic,
            inputs: vec![],
            outputs: vec![],
            join: JoinPolicy::All,
            failure: FailurePolicy::FailFast,
            max_attempts: 1,
        };
        assert!(handle_deterministic(&sem, &[]).is_err());
        assert_eq!(run_projection_net("wf").places.len(), 6);
    }
}
