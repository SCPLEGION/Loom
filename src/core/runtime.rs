use once_cell::sync::Lazy;
use tokio::runtime::Runtime;

// Shared across every async I/O feature in the app (not just directory
// scanning) so we don't spin up a runtime per call site.
pub static RUNTIME: Lazy<Runtime> = Lazy::new(|| {
    Runtime::new().expect("failed to start tokio runtime")
});
