use tauri::State;

#[derive(Clone)]
pub struct KeychainState {
    pub prefix: String,
}

/// The prefix used when `keychainPrefix` is absent, and in place of an
/// empty one.
pub const DEFAULT_KEYCHAIN_PREFIX: &str = "app-ly";

/// `<prefix>/<service>`. An empty (or blank) prefix would drop the
/// namespace and reach any app's keychain items by bare service name, so it
/// falls back to the default with a one-time warning.
fn prefixed_service(prefix: &str, service: &str) -> String {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let prefix = if prefix.trim().is_empty() {
        WARNED.call_once(|| {
            eprintln!(
                "keychainPrefix is empty; using \"{DEFAULT_KEYCHAIN_PREFIX}\" so secrets stay namespaced"
            )
        });
        DEFAULT_KEYCHAIN_PREFIX
    } else {
        prefix
    };
    format!("{prefix}/{service}")
}

#[tauri::command]
pub fn shell_secret_set(
    state: State<KeychainState>,
    service: String,
    account: String,
    password: String,
) -> Result<(), String> {
    let prefixed = prefixed_service(&state.prefix, &service);
    let entry =
        keyring::Entry::new(&prefixed, &account).map_err(|e| format!("keyring entry: {e}"))?;
    entry
        .set_password(&password)
        .map_err(|e| format!("set secret: {e}"))
}

#[tauri::command]
pub fn shell_secret_get(
    state: State<KeychainState>,
    service: String,
    account: String,
) -> Result<String, String> {
    let prefixed = prefixed_service(&state.prefix, &service);
    let entry =
        keyring::Entry::new(&prefixed, &account).map_err(|e| format!("keyring entry: {e}"))?;
    entry.get_password().map_err(|e| format!("get secret: {e}"))
}

#[tauri::command]
pub fn shell_secret_delete(
    state: State<KeychainState>,
    service: String,
    account: String,
) -> Result<(), String> {
    let prefixed = prefixed_service(&state.prefix, &service);
    let entry =
        keyring::Entry::new(&prefixed, &account).map_err(|e| format!("keyring entry: {e}"))?;
    entry
        .delete_credential()
        .map_err(|e| format!("delete secret: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_are_always_namespaced() {
        assert_eq!(prefixed_service("myapp", "api"), "myapp/api");
        assert_eq!(prefixed_service("", "api"), "app-ly/api");
        assert_eq!(prefixed_service("  ", "api"), "app-ly/api");
    }
}
