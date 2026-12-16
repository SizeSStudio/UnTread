use std::future::Future;
use std::time::Duration;

/// Hard upper bound for every async integration test in `crates/ut-node/tests` so a future
/// deadlock, missing shutdown, or unbounded wait fails fast instead of wedging CI.
pub(crate) const ASYNC_TEST_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) async fn run_bounded<F: Future<Output = ()>>(name: &str, fut: F) {
    tokio::time::timeout(ASYNC_TEST_TIMEOUT, fut)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "integration test `{name}` exceeded {}s hard timeout",
                ASYNC_TEST_TIMEOUT.as_secs()
            )
        });
}
