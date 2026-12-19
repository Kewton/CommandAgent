#![cfg(unix)]

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use commandagent::config::credentials_store::{
    StoreState, load_from_home, register_store, resolve,
};
use commandagent::sensitive_data::{
    CollectionRefusal, MAX_CATALOG_VALUES, MAX_DOTENV_BYTES, SecretCatalog,
};

struct FakeHome {
    _dir: tempfile::TempDir,
    home: PathBuf,
}

impl FakeHome {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        Self { _dir: dir, home }
    }

    fn with_store(contents: &str) -> Self {
        let fake = Self::new();
        let store_dir = fake.home.join(".commandagent");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&store_dir)
            .unwrap();
        write_private(&store_dir.join("credentials.env"), contents.as_bytes());
        fake
    }

    fn with_store_bytes(bytes: &[u8]) -> Self {
        let fake = Self::new();
        let store_dir = fake.home.join(".commandagent");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&store_dir)
            .unwrap();
        write_private(&store_dir.join("credentials.env"), bytes);
        fake
    }

    fn store_path(&self) -> PathBuf {
        self.home.join(".commandagent/credentials.env")
    }

    fn dir_path(&self) -> PathBuf {
        self.home.join(".commandagent")
    }
}

fn write_private(path: &Path, bytes: &[u8]) {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = options.open(path).unwrap();
    file.write_all(bytes).unwrap();
}

fn loaded(contents: &str) -> (FakeHome, commandagent::config::credentials_store::Store) {
    let fake = FakeHome::with_store(contents);
    match load_from_home(&fake.home) {
        StoreState::Loaded(store) => (fake, store),
        other => panic!("expected a loaded store, got {other:?}"),
    }
}

fn refusal_text(state: &StoreState) -> String {
    match state {
        StoreState::Refused(refusal) => refusal.to_string(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn absent_when_store_or_usable_home_is_missing() {
    let fake = FakeHome::new();
    assert_eq!(load_from_home(&fake.home), StoreState::Absent);
    assert_eq!(load_from_home(Path::new("")), StoreState::Absent);
    assert_eq!(
        load_from_home(Path::new("relative/home")),
        StoreState::Absent
    );

    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing-home");
    assert_eq!(load_from_home(&missing), StoreState::Absent);
}

#[test]
fn loaded_store_resolves_the_last_duplicate_and_registers_every_value() {
    let (fake, store) = loaded(
        "CUSTOM_KEY=iss1358-first-value-12345\nCUSTOM_KEY=iss1358-second-value-67890\nEMPTY_KEY=\n",
    );
    assert_eq!(store.len(), 2);
    assert_eq!(store.pairs().len(), 3);
    assert_eq!(
        resolve(&store, "CUSTOM_KEY"),
        Some("iss1358-second-value-67890")
    );
    assert_eq!(resolve(&store, "EMPTY_KEY"), None);
    assert_eq!(resolve(&store, "MISSING_KEY"), None);

    let state = load_from_home(&fake.home);
    let shown = format!("{state:?}");
    assert!(!shown.contains("iss1358-first-value"), "{shown}");
    assert!(!shown.contains("iss1358-second-value"), "{shown}");
    assert!(!shown.contains("CUSTOM_KEY"), "{shown}");

    let mut catalog = SecretCatalog::new();
    register_store(&mut catalog, &store).unwrap();
    assert!(catalog.contains("iss1358-first-value-12345"));
    assert!(catalog.contains("iss1358-second-value-67890"));
}

#[test]
fn symlinked_or_non_directory_commandagent_is_ignored_without_reading() {
    let secret = "iss1358-ignored-canary-123456";
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let outside = dir.path().join("outside");
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
    let file = outside.join("credentials.env");
    write_private(&file, secret.as_bytes());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    std::os::unix::fs::symlink(&outside, home.join(".commandagent")).unwrap();

    let state = load_from_home(&home);
    match &state {
        StoreState::Ignored(reason) => assert!(reason.contains("symlink"), "{reason}"),
        other => panic!("expected ignored, got {other:?}"),
    }
    assert!(!format!("{state:?}").contains(secret));

    let empty_target = dir.path().join("empty-target");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&empty_target)
        .unwrap();
    let home2 = dir.path().join("home2");
    fs::DirBuilder::new().mode(0o700).create(&home2).unwrap();
    std::os::unix::fs::symlink(&empty_target, home2.join(".commandagent")).unwrap();
    assert!(matches!(
        load_from_home(&home2),
        StoreState::Ignored(reason) if reason.contains("symlink")
    ));

    let home3 = dir.path().join("home3");
    fs::DirBuilder::new().mode(0o700).create(&home3).unwrap();
    fs::write(home3.join(".commandagent"), "not a directory\n").unwrap();
    assert!(matches!(
        load_from_home(&home3),
        StoreState::Ignored(reason) if reason.contains("not a directory")
    ));
}

#[test]
fn refuses_symlink_broad_mode_nonregular_hardlink_and_invalid_content() {
    let secret = "iss1358-refusal-canary-123456";

    // Symlinked credentials.env.
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let store_dir = home.join(".commandagent");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&store_dir)
        .unwrap();
    let target = dir.path().join("target.env");
    write_private(&target, secret.as_bytes());
    std::os::unix::fs::symlink(&target, store_dir.join("credentials.env")).unwrap();
    let state = load_from_home(&home);
    let text = refusal_text(&state);
    assert!(text.contains("symlink"), "{text}");
    assert!(!text.contains(secret), "{text}");
    assert!(!format!("{state:?}").contains(secret));

    // Group/world readable store file.
    let fake = FakeHome::with_store(&format!("CUSTOM_KEY={secret}\n"));
    fs::set_permissions(fake.store_path(), fs::Permissions::from_mode(0o644)).unwrap();
    let text = refusal_text(&load_from_home(&fake.home));
    assert!(text.contains("0600") || text.contains("group"), "{text}");
    assert!(!text.contains(secret), "{text}");

    // Group-writable parent directory.
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("group-home");
    let store_dir = home.join(".commandagent");
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&store_dir)
        .unwrap();
    let group_writable = 0o700 | 0o070;
    fs::set_permissions(&store_dir, fs::Permissions::from_mode(group_writable)).unwrap();
    write_private(
        &store_dir.join("credentials.env"),
        format!("CUSTOM_KEY={secret}\n").as_bytes(),
    );
    let text = refusal_text(&load_from_home(&home));
    assert!(text.contains("group"), "{text}");

    // Hard-linked store file.
    let fake = FakeHome::with_store(&format!("CUSTOM_KEY={secret}\n"));
    fs::hard_link(fake.store_path(), fake.home.join("other-link")).unwrap();
    let text = refusal_text(&load_from_home(&fake.home));
    assert!(text.contains("hard link"), "{text}");

    // A directory named credentials.env.
    let fake = FakeHome::new();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(fake.dir_path())
        .unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(fake.dir_path().join("credentials.env"))
        .unwrap();
    let text = refusal_text(&load_from_home(&fake.home));
    assert!(text.contains("regular file"), "{text}");

    // Invalid UTF-8.
    let fake = FakeHome::with_store_bytes(&[b'K', b'=', 0xff, b'\n']);
    let text = refusal_text(&load_from_home(&fake.home));
    assert!(text.contains("UTF-8"), "{text}");

    // Larger than the dotenv cap.
    let fake = FakeHome::with_store_bytes(&vec![b'#'; MAX_DOTENV_BYTES + 1]);
    let state = load_from_home(&fake.home);
    assert!(
        matches!(
            state,
            StoreState::Refused(CollectionRefusal::FileTooLarge { .. })
        ),
        "{state:?}"
    );
}

#[test]
fn register_store_counts_existing_entries_and_fails_closed() {
    let rows = |count: usize| {
        (0..count)
            .map(|index| format!("CUSTOM_{index}_KEY=iss1358-value-{index:05}-padded\n"))
            .collect::<String>()
    };
    let built_in = |catalog: &mut SecretCatalog| {
        catalog
            .register_credential("OPENAI_API_KEY", "iss1358-builtin-openai-0001")
            .unwrap();
        catalog
            .register_credential("GEMINI_API_KEY", "iss1358-builtin-gemini-0002")
            .unwrap();
        catalog
            .register_credential("LM_STUDIO_API_TOKEN", "iss1358-builtin-lmstudio-0003")
            .unwrap();
    };

    let (_over_dir, over) = loaded(&rows(MAX_CATALOG_VALUES - 2));
    let mut catalog = SecretCatalog::new();
    built_in(&mut catalog);
    let refusal = register_store(&mut catalog, &over).unwrap_err();
    assert!(
        matches!(refusal, CollectionRefusal::TooManyValues { .. }),
        "{refusal:?}"
    );

    let (_fit_dir, fits) = loaded(&rows(MAX_CATALOG_VALUES - 3));
    let mut catalog = SecretCatalog::new();
    built_in(&mut catalog);
    register_store(&mut catalog, &fits).unwrap();
    assert_eq!(catalog.len(), MAX_CATALOG_VALUES);
    assert!(catalog.contains("iss1358-value-00000-padded"));
}
