use anyhow::Result;
use std::ffi::OsString;
use std::future::Future;
use std::time::Duration;

pub(crate) const E2E_TIMEOUT: Duration = Duration::from_secs(10);
// Full all-column pagination is intentionally slower than a key-only scan; keep
// a finite local-snapshot budget that accommodates the complete read-only copy.

pub(crate) const PUBLIC_SNAPSHOT_E2E_TIMEOUT: Duration = Duration::from_secs(5_400);

pub(crate) const TWO_INSTANCE_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) static MCP_TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct TestEnvironmentRestore(Vec<(&'static str, Option<OsString>)>);

impl TestEnvironmentRestore {
    pub(crate) fn capture(keys: &[&'static str]) -> Self {
        Self(
            keys.iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect(),
        )
    }
}

impl Drop for TestEnvironmentRestore {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            unsafe {
                if let Some(value) = value {
                    std::env::set_var(key, value);
                } else {
                    std::env::remove_var(key);
                }
            }
        }
    }
}

pub(crate) async fn within_timeout<T>(
    scenario: &str,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(E2E_TIMEOUT, future)
        .await
        .map_err(|_| anyhow::anyhow!("{scenario} exceeded {E2E_TIMEOUT:?}"))?
}

pub(crate) async fn within_snapshot_timeout<T>(
    scenario: &str,
    future: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(PUBLIC_SNAPSHOT_E2E_TIMEOUT, future)
        .await
        .map_err(|_| anyhow::anyhow!("{scenario} exceeded {PUBLIC_SNAPSHOT_E2E_TIMEOUT:?}"))?
}
