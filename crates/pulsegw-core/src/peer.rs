use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::CircuitBreakerConfig;
use crate::upstream::UpstreamNode;

/// Circuit breaker states encoded as u8 for lock-free transitions.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CircuitState {
    Closed = 0,
    Open = 1,
    HalfOpen = 2,
}

impl CircuitState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => CircuitState::Open,
            2 => CircuitState::HalfOpen,
            _ => CircuitState::Closed,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CircuitState::Closed => "closed",
            CircuitState::Open => "open",
            CircuitState::HalfOpen => "half_open",
        }
    }
}

/// Per-peer runtime state shared across requests via atomics.
#[derive(Debug)]
pub struct PeerState {
    pub node: UpstreamNode,
    pub index: usize,
    pub healthy: AtomicBool,
    pub consecutive_failures: AtomicU32,
    pub consecutive_successes: AtomicU32,
    pub circuit_state: AtomicU8,
    pub circuit_failures: AtomicU32,
    pub circuit_successes: AtomicU32,
    /// UNIX millis when circuit opened (for open_ms expiry).
    pub circuit_opened_at_ms: AtomicU64,
    /// In-flight requests (least_conn).
    pub active_conns: AtomicUsize,
}

impl PeerState {
    pub fn new(node: UpstreamNode, index: usize) -> Self {
        Self {
            node,
            index,
            healthy: AtomicBool::new(true),
            consecutive_failures: AtomicU32::new(0),
            consecutive_successes: AtomicU32::new(0),
            circuit_state: AtomicU8::new(CircuitState::Closed as u8),
            circuit_failures: AtomicU32::new(0),
            circuit_successes: AtomicU32::new(0),
            circuit_opened_at_ms: AtomicU64::new(0),
            active_conns: AtomicUsize::new(0),
        }
    }

    pub fn acquire(&self) {
        self.active_conns.fetch_add(1, Ordering::Relaxed);
    }

    pub fn release(&self) {
        self.active_conns.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn active(&self) -> usize {
        self.active_conns.load(Ordering::Relaxed)
    }


    pub fn is_healthy(&self) -> bool {
        self.healthy.load(Ordering::Acquire)
    }

    pub fn mark_success(&self, unhealthy_threshold: u32, healthy_threshold: u32) {
        self.consecutive_failures.store(0, Ordering::Release);
        let ok = self.consecutive_successes.fetch_add(1, Ordering::AcqRel) + 1;
        if ok >= healthy_threshold {
            self.healthy.store(true, Ordering::Release);
        }
        let _ = unhealthy_threshold;
    }

    pub fn mark_failure(&self, unhealthy_threshold: u32) {
        self.consecutive_successes.store(0, Ordering::Release);
        let fail = self.consecutive_failures.fetch_add(1, Ordering::AcqRel) + 1;
        if fail >= unhealthy_threshold {
            self.healthy.store(false, Ordering::Release);
        }
    }

    pub fn set_healthy(&self, healthy: bool) {
        self.healthy.store(healthy, Ordering::Release);
        if healthy {
            self.consecutive_failures.store(0, Ordering::Release);
            self.consecutive_successes.store(0, Ordering::Release);
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_millis() as u64
    }

    /// Returns true if this peer may accept traffic under the circuit breaker.
    pub fn circuit_allows(&self, cfg: Option<&CircuitBreakerConfig>) -> bool {
        let Some(cfg) = cfg else {
            return true;
        };
        let state = CircuitState::from_u8(self.circuit_state.load(Ordering::Acquire));
        match state {
            CircuitState::Closed => true,
            CircuitState::Open => {
                let opened = self.circuit_opened_at_ms.load(Ordering::Acquire);
                let elapsed = Self::now_ms().saturating_sub(opened);
                if elapsed >= cfg.open_ms {
                    // Transition Open → HalfOpen
                    let _ = self.circuit_state.compare_exchange(
                        CircuitState::Open as u8,
                        CircuitState::HalfOpen as u8,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    );
                    self.circuit_successes.store(0, Ordering::Release);
                    true
                } else {
                    false
                }
            }
            CircuitState::HalfOpen => true,
        }
    }

    pub fn circuit_on_success(&self, cfg: Option<&CircuitBreakerConfig>) {
        let Some(cfg) = cfg else {
            return;
        };
        let state = CircuitState::from_u8(self.circuit_state.load(Ordering::Acquire));
        match state {
            CircuitState::HalfOpen => {
                let ok = self.circuit_successes.fetch_add(1, Ordering::AcqRel) + 1;
                if ok >= cfg.success_threshold {
                    self.circuit_state
                        .store(CircuitState::Closed as u8, Ordering::Release);
                    self.circuit_failures.store(0, Ordering::Release);
                    self.circuit_successes.store(0, Ordering::Release);
                }
            }
            CircuitState::Closed => {
                self.circuit_failures.store(0, Ordering::Release);
            }
            CircuitState::Open => {}
        }
    }

    /// Record a failure. Returns `true` when the circuit transitions to Open.
    pub fn circuit_on_failure(&self, cfg: Option<&CircuitBreakerConfig>) -> bool {
        let Some(cfg) = cfg else {
            return false;
        };
        let state = CircuitState::from_u8(self.circuit_state.load(Ordering::Acquire));
        match state {
            CircuitState::Closed => {
                let fail = self.circuit_failures.fetch_add(1, Ordering::AcqRel) + 1;
                if fail >= cfg.failure_threshold {
                    self.circuit_state
                        .store(CircuitState::Open as u8, Ordering::Release);
                    self.circuit_opened_at_ms
                        .store(Self::now_ms(), Ordering::Release);
                    return true;
                }
                false
            }
            CircuitState::HalfOpen => {
                self.circuit_state
                    .store(CircuitState::Open as u8, Ordering::Release);
                self.circuit_opened_at_ms
                    .store(Self::now_ms(), Ordering::Release);
                self.circuit_successes.store(0, Ordering::Release);
                true
            }
            CircuitState::Open => false,
        }
    }

    pub fn circuit_state(&self) -> CircuitState {
        CircuitState::from_u8(self.circuit_state.load(Ordering::Acquire))
    }
}

/// Helper used by unit tests for deterministic time-independent checks.
#[allow(dead_code)]
pub fn peer_created_at_for_tests() -> Instant {
    Instant::now()
}
