//! Secret source resolution and the run's secret catalog (Issue #1358).
//!
//! This leaf holds the moved bodies that used to live in `config.rs`. The
//! process-environment reader stays in `config.rs`; the values are passed in,
//! so this module never calls `startup_credentials`.

use std::collections::HashMap;
use std::path::Path;

use crate::sensitive_data::{
    CollectionFailure, CollectionRefusal, MIN_GENERIC_SECRET_LEN, SecretCatalog,
    collect_scoped_dotenv,
};

use super::credentials_store::{Store, StoreState, collection_refusal, register_store, resolve};

/// Resolve a credential: process environment, then the loaded store, then the
/// workspace `.env` for callers that keep that fallback (Gemini).
pub(crate) fn load_api_key(
    workspace_root: &Path,
    name: &str,
    process: Option<&str>,
    store: Option<&Store>,
) -> anyhow::Result<String> {
    if let Some(value) = process.filter(|value| !value.trim().is_empty()) {
        return Ok(value.to_string());
    }
    if let Some(value) = store.and_then(|store| resolve(store, name)) {
        return Ok(value.to_string());
    }
    let env = read_dotenv(workspace_root);
    env.get(name)
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "{name} is not set. Set {name} in the environment or workspace .env, then run `commandagent --doctor`."
            )
        })
}

/// Resolve a credential from the process environment and then the loaded store,
/// without the workspace `.env` fallback.
pub(crate) fn load_process_api_key(
    name: &str,
    process: Option<&str>,
    store: Option<&Store>,
) -> anyhow::Result<String> {
    if let Some(value) = process.filter(|value| !value.trim().is_empty()) {
        return Ok(value.to_string());
    }
    if let Some(value) = store.and_then(|store| resolve(store, name)) {
        return Ok(value.to_string());
    }
    Err(anyhow::anyhow!(
        "{name} is not set. Set {name} in the process environment, then run `commandagent --doctor`."
    ))
}

pub(crate) fn read_dotenv(workspace_root: &Path) -> HashMap<String, String> {
    let path = workspace_root.join(".env");
    let Ok(content) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            let value = value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
            Some((key.trim().to_string(), value))
        })
        .collect()
}

/// Build the run's secret sources: the held values and built-in or compatible
/// process keys first, then the credentials store, then the bounded root dotenv
/// values. Any refusal is returned with the partial catalog so the caller can
/// scrub the refusal and fail closed.
pub(crate) fn build_secret_sources(
    root: &Path,
    built_in: &[(String, String)],
    compatible: Option<(&str, &str)>,
    held: &[&str],
    store_state: &StoreState,
) -> Result<SecretCatalog, CollectionFailure> {
    let mut catalog = SecretCatalog::new();
    let mut refusals: Vec<CollectionRefusal> = Vec::new();
    for (name, value) in built_in {
        if value.trim().is_empty() {
            continue;
        }
        if let Err(refusal) = catalog.register_credential(name, value) {
            refusals.push(collection_refusal(name, refusal));
        }
    }
    if let Some((name, value)) = compatible
        && !value.trim().is_empty()
        && let Err(refusal) = catalog.register_credential(name, value)
    {
        refusals.push(collection_refusal(name, refusal));
    }
    for value in held {
        if value.trim().chars().count() >= MIN_GENERIC_SECRET_LEN
            && let Err(refusal) = catalog.register_credential("received", value)
        {
            refusals.push(collection_refusal("received", refusal));
        }
    }
    match store_state {
        StoreState::Loaded(store) => {
            if let Err(refusal) = register_store(&mut catalog, store) {
                refusals.push(refusal);
            }
        }
        StoreState::Refused(refusal) => refusals.push(refusal.clone()),
        StoreState::Absent | StoreState::Ignored(_) => {}
    }
    match collect_scoped_dotenv(root) {
        Ok(collection) => {
            if let Err(refusal) = catalog.try_merge(&collection.catalog) {
                refusals.push(collection_refusal("dotenv", refusal));
            }
        }
        Err(failure) => {
            if let Err(refusal) = catalog.try_merge(&failure.catalog) {
                refusals.push(collection_refusal("dotenv", refusal));
            }
            refusals.extend(failure.refusals);
        }
    }
    if refusals.is_empty() {
        Ok(catalog)
    } else {
        Err(CollectionFailure { refusals, catalog })
    }
}

/// Stage the loaded store's values as soon as config resolution begins, so
/// early validation errors are scrubbed with the store's values too. Catalog
/// capacity and refusal handling stay with [`build_secret_sources`].
pub(crate) fn stage_store_values(store_state: &StoreState) {
    let StoreState::Loaded(store) = store_state else {
        return;
    };
    for (name, value) in store.pairs() {
        if value.trim().is_empty() {
            continue;
        }
        let _ = crate::sensitive_data::config_staging::register_credential(name, value);
    }
}

/// A one-time startup notice for the interactive REPL when Gemini is selected
/// and its key comes from the deprecated workspace `.env` fallback.
pub(crate) fn workspace_dotenv_notice(
    gemini_selected: bool,
    process: Option<&str>,
    store: Option<&Store>,
    root: &Path,
) -> Option<String> {
    if !gemini_selected {
        return None;
    }
    if process.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }
    if store.is_some_and(|store| resolve(store, "GEMINI_API_KEY").is_some()) {
        return None;
    }
    let dotenv = read_dotenv(root);
    let present = dotenv
        .get("GEMINI_API_KEY")
        .is_some_and(|value| !value.trim().is_empty());
    present.then(|| {
        "warning: GEMINI_API_KEY is read from the workspace .env file, which is deprecated. Move it to ~/.commandagent/credentials.env (recommended) or the process environment, then run `commandagent --doctor`.".to_string()
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    use super::*;
    use crate::sensitive_data::MAX_CATALOG_VALUES;

    fn loaded_store(contents: &str) -> (tempfile::TempDir, StoreState) {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = dir.path().join("home/.commandagent");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&store_dir)
            .unwrap();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let mut file = options.open(store_dir.join("credentials.env")).unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        let state = crate::config::credentials_store::load_from_home(&dir.path().join("home"));
        (dir, state)
    }

    fn loaded_ref(contents: &str) -> (tempfile::TempDir, Store) {
        let (dir, state) = loaded_store(contents);
        match state {
            StoreState::Loaded(store) => (dir, store),
            other => panic!("expected loaded store, got {other:?}"),
        }
    }

    #[test]
    fn load_api_key_resolves_process_then_store_then_workspace_dotenv() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(".env"),
            "GEMINI_API_KEY=iss1358-dotenv-secret-123456\n",
        )
        .unwrap();
        let (_dir, store) = loaded_ref("GEMINI_API_KEY=iss1358-store-secret-123456\n");

        assert_eq!(
            load_api_key(
                root.path(),
                "GEMINI_API_KEY",
                Some("iss1358-process-secret"),
                Some(&store)
            )
            .unwrap(),
            "iss1358-process-secret"
        );
        assert_eq!(
            load_api_key(root.path(), "GEMINI_API_KEY", None, Some(&store)).unwrap(),
            "iss1358-store-secret-123456"
        );
        assert_eq!(
            load_api_key(root.path(), "GEMINI_API_KEY", None, None).unwrap(),
            "iss1358-dotenv-secret-123456"
        );
        assert_eq!(
            load_process_api_key("GEMINI_API_KEY", None, Some(&store)).unwrap(),
            "iss1358-store-secret-123456"
        );
        assert!(load_process_api_key("GEMINI_API_KEY", None, None).is_err());
    }

    #[test]
    fn build_secret_sources_registers_store_before_dotenv_and_enforces_the_cap() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(".env"),
            "WORKSPACE_ONLY_TOKEN=iss1358-dotenv-value-123456\n",
        )
        .unwrap();
        let built_in = vec![
            (
                "OPENAI_API_KEY".to_string(),
                "iss1358-builtin-openai-0001".to_string(),
            ),
            (
                "GEMINI_API_KEY".to_string(),
                "iss1358-builtin-gemini-0002".to_string(),
            ),
            (
                "LM_STUDIO_API_TOKEN".to_string(),
                "iss1358-builtin-lmstudio-0003".to_string(),
            ),
        ];
        let store_contents = |count: usize| {
            (0..count)
                .map(|index| format!("CUSTOM_{index}_KEY=iss1358-store-value-{index:05}-padded\n"))
                .collect::<String>()
        };
        let (_dir_over, over) = loaded_store(&store_contents(MAX_CATALOG_VALUES - 2));
        let failure = build_secret_sources(root.path(), &built_in, None, &[], &over).unwrap_err();
        assert!(
            failure
                .refusals
                .iter()
                .any(|refusal| matches!(refusal, CollectionRefusal::TooManyValues { .. })),
            "{:?}",
            failure.refusals
        );

        let (_dir_fit, fits) = loaded_store(&store_contents(MAX_CATALOG_VALUES - 4));
        let catalog = build_secret_sources(root.path(), &built_in, None, &[], &fits).unwrap();
        assert_eq!(catalog.len(), MAX_CATALOG_VALUES);
        assert!(catalog.contains("iss1358-store-value-00000-padded"));
        assert!(catalog.contains("iss1358-dotenv-value-123456"));
        assert!(catalog.contains("iss1358-builtin-openai-0001"));
    }

    #[test]
    fn build_secret_sources_refuses_a_refused_store_and_skips_ignored() {
        let root = tempfile::tempdir().unwrap();
        let refusal = CollectionRefusal::Read {
            path: "~/.commandagent/credentials.env".to_string(),
            message: "credentials.env is a symlink".to_string(),
        };
        let failure = build_secret_sources(
            root.path(),
            &[],
            None,
            &[],
            &StoreState::Refused(refusal.clone()),
        )
        .unwrap_err();
        assert_eq!(failure.refusals, vec![refusal]);

        for state in [
            StoreState::Absent,
            StoreState::Ignored("~/.commandagent is a symlink".to_string()),
        ] {
            let catalog = build_secret_sources(root.path(), &[], None, &[], &state).unwrap();
            assert!(catalog.is_empty());
        }
    }

    #[test]
    fn workspace_dotenv_notice_only_for_selected_gemini_with_workspace_key() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(".env"),
            "GEMINI_API_KEY=iss1358-dotenv-secret-123456\n",
        )
        .unwrap();
        assert!(workspace_dotenv_notice(false, None, None, root.path()).is_none());
        let notice = workspace_dotenv_notice(true, None, None, root.path()).unwrap();
        assert!(notice.contains("deprecated"), "{notice}");
        assert!(!notice.contains("iss1358-dotenv-secret"));
        assert!(workspace_dotenv_notice(true, Some("process-secret"), None, root.path()).is_none());

        let (_dir, store) = loaded_ref("GEMINI_API_KEY=iss1358-store-secret-123456\n");
        assert!(workspace_dotenv_notice(true, None, Some(&store), root.path()).is_none());

        let empty = tempfile::tempdir().unwrap();
        assert!(workspace_dotenv_notice(true, None, None, empty.path()).is_none());
    }

    #[test]
    fn read_dotenv_parses_quotes_and_ignores_comments() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(".env"),
            "# comment\nKEY=\"quoted secret\"\nOTHER='single'\n",
        )
        .unwrap();
        let env = read_dotenv(root.path());
        assert_eq!(env.get("KEY").map(String::as_str), Some("quoted secret"));
        assert_eq!(env.get("OTHER").map(String::as_str), Some("single"));
    }
}
