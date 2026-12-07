//! The optional time limit of one `/mcp` request (`deadline_ms` in the URL), for a client that gives
//! up after a fixed time (mcpfs waits 5 seconds). It lives for that request and is stored nowhere.
//! `recall` and `reflect` read what is left and answer with less; the tools that cannot are refused
//! before they start (`tools::registry::SLOW_TOOLS`).

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

#[derive(Clone, Copy)]
pub struct Deadline {
    ms: u64,
    until: Instant,
}

impl Deadline {
    /// `ms` milliseconds from now.
    pub fn starting_now(ms: u64) -> Self {
        Self { ms, until: Instant::now() + Duration::from_millis(ms) }
    }
}

tokio::task_local! {
    static CURRENT: Deadline;
}

/// Runs `fut` under `deadline`; with `None`, with no limit.
pub async fn within<F: Future>(deadline: Option<Deadline>, fut: F) -> F::Output {
    match deadline {
        Some(d) => CURRENT.scope(d, fut).await,
        None => fut.await,
    }
}

/// The deadline the current request asked for, in milliseconds.
pub fn requested_ms() -> Option<u64> {
    CURRENT.try_with(|d| d.ms).ok()
}

/// The time left less `reserve` (kept back to build and send the reply), never below zero. `None`
/// when the request has no deadline.
pub fn left(reserve: Duration) -> Option<Duration> {
    CURRENT.try_with(|d| d.until.saturating_duration_since(Instant::now()).saturating_sub(reserve)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn time_left_runs_down_and_stops_at_zero() {
        assert_eq!(left(Duration::ZERO), None);
        within(Some(Deadline::starting_now(2_000)), async {
            assert_eq!(requested_ms(), Some(2_000));
            assert_eq!(left(Duration::from_millis(500)), Some(Duration::from_millis(1_500)));
            tokio::time::advance(Duration::from_millis(1_800)).await;
            assert_eq!(left(Duration::ZERO), Some(Duration::from_millis(200)));
            assert_eq!(left(Duration::from_millis(500)), Some(Duration::ZERO));
        })
        .await;
        assert_eq!(requested_ms(), None);
    }
}
