//! Where the terminal app keeps its conversations.
//!
//! Unit tests build the whole app, and it saves as it goes. They get a folder
//! of their own, so they never add to the history of whoever runs them.

use std::path::PathBuf;

use maestro_local_host::session::SessionManager;

#[cfg(not(test))]
pub(crate) fn app_sessions(cwd: impl Into<String>) -> SessionManager {
    SessionManager::new(cwd)
}

#[cfg(not(test))]
pub(crate) fn app_session_index() -> Option<PathBuf> {
    maestro_local_host::session::default_index_path()
}

#[cfg(test)]
thread_local! {
    static HOME: tempfile::TempDir = tempfile::tempdir().expect("test session home");
}

#[cfg(test)]
pub(crate) fn app_sessions(cwd: impl Into<String>) -> SessionManager {
    let folder = HOME.with(|home| home.path().join("sessions").join("test"));
    SessionManager::with_sessions_dir(cwd, folder)
}

#[cfg(test)]
pub(crate) fn app_session_index() -> Option<PathBuf> {
    Some(HOME.with(|home| home.path().join("session-index.json")))
}
