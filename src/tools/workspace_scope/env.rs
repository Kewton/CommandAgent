//! The proxy and package-index variables that the container scope passes on.
//!
//! [`passes`] is the only question the child environment asks. The answer is
//! decided once per run, after the secrets of the values are registered: a
//! variable whose secret the run's catalog does not hold does not pass.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::sync::Arc;

use super::WorkspaceScopeArg;
use crate::config::Config;
use crate::sensitive_data::{
    self, MIN_GENERIC_SECRET_LEN, RegistrationRefusal, SecretCatalog, config_staging,
};
use crate::tools::profile_tools::protocol::encode_base64;
use crate::tui::boundary_shell::locale::GateOneLocale;

/// The decision of one run. Its `Debug` form shows no value: the catalog hides
/// what it holds.
#[derive(Debug, Default)]
pub(super) struct Decision {
    names: BTreeSet<String>,
    secrets: SecretCatalog,
    short: bool,
    withheld: bool,
}

/// Whether a child gets the parent's variable `key`.
pub(crate) fn passes(key: &str) -> bool {
    crate::tools::workspace_scope::is_container()
        && super::passed_env().is_some_and(|decision| decision.names.contains(key))
}

/// The registered secrets of the variables, for a catalog that is built again
/// for another folder.
pub(crate) fn secrets() -> SecretCatalog {
    super::passed_env().map_or_else(SecretCatalog::new, |decision| decision.secrets.clone())
}

const SHORT: [&str; 2] = [
    "warning: a proxy or package-index variable holds a password or token shorter than 8 characters. It is passed to commands, but CommandAgent cannot hide it in the output.",
    "警告: proxy または package-index の変数に、8 文字より短い password か token が入っています。コマンドには渡しますが、出力の中では伏せられません。",
];
const WITHHELD: [&str; 2] = [
    "warning: one or more proxy or package-index variables are not passed to commands, because CommandAgent cannot hide the password or token in them.",
    "警告: proxy または package-index の変数のうち 1 つ以上を、コマンドに渡しません。中の password か token を、出力で伏せられないためです。",
];

/// The lines to show once at the start of the run, without a name or a value.
pub(crate) fn warnings() -> Vec<&'static str> {
    let ja = usize::from(super::locale() == GateOneLocale::Ja);
    super::passed_env().map_or_else(Vec::new, |decision| {
        let lines = [(decision.short, SHORT), (decision.withheld, WITHHELD)];
        let shown = lines.into_iter().filter(|(holds, _)| *holds);
        shown.map(|(_, line)| line[ja]).collect()
    })
}

/// Stage the secrets of the variables before the configuration can be refused.
pub(crate) fn stage(scope: Option<WorkspaceScopeArg>, offline: bool) {
    for piece in pieces_to_stage(scope, offline) {
        let _ = config_staging::register_plain(&piece);
    }
}

/// Stage the sources of the run. They come first when the catalog cannot hold
/// everything: what is left out of it here is not passed to commands later.
pub(crate) fn stage_sources(
    scope: Option<WorkspaceScopeArg>,
    offline: bool,
    sources: &SecretCatalog,
) -> Result<(), RegistrationRefusal> {
    let pieces = pieces_to_stage(scope, offline);
    let result = config_staging::try_merge(sources);
    if result.is_ok() || pieces.is_empty() {
        return result;
    }
    let staged = config_staging::take();
    config_staging::begin();
    for value in staged.values() {
        if !pieces.iter().any(|piece| piece.trim() == value) {
            config_staging::register_plain(value)?;
        }
    }
    config_staging::try_merge(sources)?;
    stage(scope, offline);
    Ok(())
}

/// Decide for a run whose secrets are registered.
pub(super) fn decide(config: &Config) -> Arc<Decision> {
    let compatible = config.openai_compatible.as_ref();
    let key = compatible.and_then(|compatible| compatible.api_key_env.as_deref());
    let run = sensitive_data::registered_for(Some(&config.workspace_root)).unwrap_or_default();
    let variables = std::env::vars_os();
    Arc::new(decide_with(variables, config.offline, key, run.catalog()))
}

fn decide_with(
    variables: impl Iterator<Item = (OsString, OsString)>,
    offline: bool,
    key: Option<&str>,
    catalog: &SecretCatalog,
) -> Decision {
    let mut decision = Decision::default();
    for (name, value) in variables {
        let Some(name) = name.to_str().filter(|name| is_named(name, offline, key)) else {
            continue;
        };
        let Some(pieces) = secret_pieces(name, &value) else {
            decision.withheld = true;
            continue;
        };
        let (mut hidden, mut short) = (true, false);
        for (text, secret) in &pieces {
            if text.trim().chars().count() < MIN_GENERIC_SECRET_LEN {
                short |= secret;
            } else if catalog.values().iter().any(|value| value == text.trim()) {
                decision.secrets.register(text);
            } else {
                hidden = false;
            }
        }
        decision.withheld |= !hidden;
        if hidden {
            decision.short |= short;
            decision.names.insert(name.to_string());
        }
    }
    decision
}

fn is_named(name: &str, offline: bool, key: Option<&str>) -> bool {
    let proxy = matches!(
        name,
        "http_proxy" | "https_proxy" | "no_proxy" | "HTTP_PROXY" | "HTTPS_PROXY" | "NO_PROXY"
    );
    (proxy || name.starts_with("PIP_") || name.starts_with("UV_"))
        && !crate::startup_credentials::BUILT_IN_CREDENTIAL_NAMES.contains(&name)
        && key != Some(name)
        && !(offline && name.to_ascii_uppercase().contains("PROXY"))
}

fn pieces_to_stage(scope: Option<WorkspaceScopeArg>, offline: bool) -> Vec<String> {
    if scope != Some(WorkspaceScopeArg::Container) {
        return Vec::new();
    }
    std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.to_str().filter(|name| is_named(name, offline, None))?;
            secret_pieces(name, &value)
        })
        .flatten()
        .map(|(text, _)| text)
        .collect()
}

/// One text to hide, and whether it is the password or token itself. The other
/// texts are forms that hold it.
type Piece = (String, bool);

/// What to hide of a value, or `None` when it cannot be read.
fn secret_pieces(name: &str, value: &OsStr) -> Option<Vec<Piece>> {
    let mut pieces = Vec::new();
    if name.eq_ignore_ascii_case("no_proxy") {
        return Some(pieces);
    }
    let value = value.to_str()?;
    // The whole value of a credential is hidden, so an `@` in it needs no rule.
    let credential = sensitive_data::is_credential_name(name);
    if credential && !value.trim().is_empty() {
        push(&mut pieces, value, true);
    }
    // White space can cut a password, so in more than one word less is read.
    let several = !credential && value.split_whitespace().nth(1).is_some();
    for word in value.split_whitespace() {
        let head = word.split("://").next().unwrap_or_default();
        if let Some((user, _)) = head.split_once('@').filter(|_| !credential) {
            if several || head != word || !user.contains(':') {
                return None;
            }
            push_userinfo(&mut pieces, word);
        }
        for (at, mark) in word.match_indices("://") {
            let text = &word[at + mark.len()..];
            if several && !text.contains('@') && !ends_with_a_port(text) {
                return None;
            }
            push_userinfo(&mut pieces, text);
        }
    }
    Some(pieces)
}

/// Whether nothing but a port number follows the host of a URL without `@`.
fn ends_with_a_port(text: &str) -> bool {
    let authority = text.split(['/', '?', '#']).next().unwrap_or_default();
    // The colons of an IPv6 host stand in brackets.
    let after = match authority.strip_prefix('[') {
        Some(host) => host.split_once(']').map_or(host, |(_, after)| after),
        None => authority.find(':').map_or("", |at| &authority[at..]),
    };
    let port = after.strip_prefix(':').unwrap_or(after);
    port.len() <= 5 && port.bytes().all(|byte| byte.is_ascii_digit())
}

/// The userinfo ends at the last `@` before the path. A password can also hold
/// a `/`, so the last `@` of the whole text is taken as an end too.
fn push_userinfo(pieces: &mut Vec<Piece>, text: &str) {
    let authority = text.split(['/', '?', '#']).next().unwrap_or_default();
    let ends = BTreeSet::from([authority.rfind('@'), text.rfind('@')]);
    for info in ends.into_iter().flatten().map(|end| &text[..end]) {
        let (user, password) = info.split_once(':').unwrap_or((info, ""));
        let secret = if password.is_empty() { user } else { password };
        if secret.is_empty() {
            continue;
        }
        push(pieces, secret, true);
        // Beside such a password the token is the user part.
        let plain = String::from_utf8_lossy(&percent_decoded(password)).into_owned();
        let filler = plain == "x-oauth-basic" || plain.chars().count() < MIN_GENERIC_SECRET_LEN;
        if filler && !user.is_empty() && !password.is_empty() {
            push(pieces, user, true);
        }
        push(pieces, info, false);
        let mut pair = percent_decoded(user);
        pair.push(b':');
        pair.extend(percent_decoded(password));
        // Without the padding, so that the text is found with and without it.
        let encoded = encode_base64(&pair);
        push(pieces, encoded.trim_end_matches('='), false);
    }
}

/// Add a text as it is written, with its `%xx` decoded, and with the digits of
/// its `%xx` in upper case, as some programs print it.
fn push(pieces: &mut Vec<Piece>, text: &str, secret: bool) {
    let decoded = String::from_utf8_lossy(&percent_decoded(text)).into_owned();
    let mut upper = text.to_string();
    for (at, _) in text.match_indices('%') {
        let code = text.get(at + 1..at + 3).unwrap_or_default();
        if code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            upper.replace_range(at + 1..at + 3, &code.to_ascii_uppercase());
        }
    }
    for form in [decoded, upper] {
        if form != text {
            pieces.push((form, secret));
        }
    }
    pieces.push((text.to_string(), secret));
}

fn percent_decoded(text: &str) -> Vec<u8> {
    let mut parts = text.split('%');
    let mut out = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let code = part.get(..2).filter(|code| !code.starts_with('+'));
        match code.and_then(|code| u8::from_str_radix(code, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                out.extend_from_slice(&part.as_bytes()[2..]);
            }
            None => out.extend_from_slice(format!("%{part}").as_bytes()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secrets_of(name: &str, value: &str) -> Option<Vec<String>> {
        let pieces = secret_pieces(name, OsStr::new(value))?;
        let mut secrets = Vec::new();
        for (text, _) in pieces.into_iter().filter(|(_, secret)| *secret) {
            if !secrets.contains(&text) {
                secrets.push(text);
            }
        }
        secrets.sort();
        Some(secrets)
    }

    fn texts_of(value: &str) -> Vec<String> {
        let pieces = secret_pieces("https_proxy", OsStr::new(value)).unwrap();
        pieces.into_iter().map(|(text, _)| text).collect()
    }

    #[test]
    fn the_password_or_token_of_a_value_is_found() {
        let rows: [(&str, &str, &[&str]); 24] = [
            ("https_proxy", "http://127.0.0.1:3128", &[]),
            ("https_proxy", "", &[]),
            (
                "https_proxy",
                "http://user:madeup-pw1@h:1/",
                &["madeup-pw1"],
            ),
            ("https_proxy", "user:madeup-pw1@h:3128", &["madeup-pw1"]),
            ("https_proxy", "http://madeup-tok@h", &["madeup-tok"]),
            ("https_proxy", "http://madeup-tok:@h", &["madeup-tok"]),
            ("https_proxy", "http://:madeup-pw1@h", &["madeup-pw1"]),
            ("https_proxy", "http://@h", &[]),
            (
                "https_proxy",
                "http://u:made/up-pw1@h:1/p",
                &["made/up-pw1"],
            ),
            ("https_proxy", "http://u:made@up-pw1@h", &["made@up-pw1"]),
            (
                "https_proxy",
                "http://u:made%2Fup%40pw@h",
                &["made%2Fup%40pw", "made/up@pw"],
            ),
            ("https_proxy", "http://u:made%zzup%2@h", &["made%zzup%2"]),
            (
                "https_proxy",
                "http://u:made%2fup%zz%2@h",
                &["made%2Fup%zz%2", "made%2fup%zz%2", "made/up%zz%2"],
            ),
            (
                "UV_INDEX",
                "one=https://u:madeup-pw1@h/s two=https://madeup-tok@h/s",
                &["madeup-pw1", "madeup-tok"],
            ),
            // Beside such a password the token stands in the user part.
            (
                "PIP_INDEX_URL",
                "https://madeup%2Dtok:x-oauth-basic@h/s",
                &["madeup%2Dtok", "madeup-tok", "x-oauth-basic"],
            ),
            (
                "PIP_INDEX_URL",
                "https://madeup-tok:x@h/s",
                &["madeup-tok", "x"],
            ),
            (
                "UV_INDEX",
                "https://h/s one=http://h:8080/s?q=a:b http://[::1] http://[::1]:3128",
                &[],
            ),
            (
                "UV_INDEX",
                "http://h:3128 http://u:madeup-pw1@h:1",
                &["madeup-pw1"],
            ),
            ("https_proxy", "http://rev:willowtree99", &[]),
            ("PIP_INDEX_URL", "https://h/simple", &[]),
            ("PIP_USERNAME", "somebody-long", &[]),
            ("UV_INDEX_A_PASSWORD", "made@up pw", &["made@up pw"]),
            ("UV_PUBLISH_TOKEN", "madeup-tok", &["madeup-tok"]),
            ("NO_PROXY", "a@b,localhost", &[]),
        ];
        for (name, value, expected) in rows {
            assert_eq!(secrets_of(name, value).unwrap(), expected, "{value}");
        }
    }

    #[test]
    fn the_whole_userinfo_and_its_base64_form_are_hidden_too() {
        // "dXNlcjptYS9kZXVw" is the base64 form of "user:ma/deup".
        let texts = texts_of("http://user:ma%2Fdeup@h");
        for expected in ["user:ma%2Fdeup", "user:ma/deup", "dXNlcjptYS9kZXVw"] {
            assert!(texts.iter().any(|text| text == expected), "{texts:?}");
        }
        // The padding is left out: "dG9rZW46" and "dTpwdw==".
        assert!(texts_of("http://token@h").contains(&"dG9rZW46".to_string()));
        assert!(texts_of("http://u:pw@h").contains(&"dTpwdw".to_string()));
        // Two addresses in one word.
        let texts = texts_of("http://u:madeup-pw1@h,http://u:madeup-pw2@h");
        for expected in ["madeup-pw1", "madeup-pw2"] {
            assert!(texts.iter().any(|text| text == expected), "{texts:?}");
        }
    }

    #[test]
    fn an_at_sign_that_no_rule_reads_makes_the_value_unreadable() {
        for value in [
            "user@h:3128",
            "http://u:pa ss@h",
            "a@b=http://h",
            "/opt/a@b/pip.conf",
        ] {
            assert_eq!(secrets_of("PIP_X", value), None, "{value}");
        }
    }

    #[test]
    fn a_password_that_white_space_cuts_makes_the_value_unreadable() {
        for value in [
            "http://rev:willowtree99 b:cedarwood77@h:9",
            "u:madeup-pw1@h http://h",
            "http://rev:willowtree99 x://b:cedarwood77@h",
            "http://rev:12345678 x://b:cedarwood77@h",
            "http://[::1]:willowtree99 x://b:cedarwood77@h",
            "http://[::1 x://b:cedarwood77@h",
        ] {
            assert_eq!(secrets_of("https_proxy", value), None, "{value}");
        }
    }

    fn decided(rows: &[(&str, &str)], offline: bool, key: Option<&str>) -> Decision {
        let mut catalog = SecretCatalog::new();
        for (name, value) in rows {
            for piece in secret_pieces(name, OsStr::new(value)).into_iter().flatten() {
                let _ = catalog.register_plain(&piece.0);
            }
        }
        let variables = rows.iter().map(|(name, value)| (name.into(), value.into()));
        decide_with(variables, offline, key, &catalog)
    }

    fn names(decision: &Decision) -> Vec<&str> {
        decision.names.iter().map(String::as_str).collect()
    }

    #[test]
    fn only_the_named_variables_pass() {
        let rows = ["http_proxy", "https_proxy", "no_proxy"]
            .into_iter()
            .chain(["HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY"])
            .chain(["PIP_X", "UV_X", "PIP_KEY", "PIP_PROXY", "UV_http_proxy"])
            .chain([
                "ALL_PROXY",
                "all_proxy",
                "AWS_X",
                "XPIP_X",
                "pip_x",
                "Http_Proxy",
            ])
            .chain(crate::startup_credentials::BUILT_IN_CREDENTIAL_NAMES)
            .map(|name| (name, "1"))
            .collect::<Vec<_>>();
        assert_eq!(
            names(&decided(&rows, false, Some("PIP_KEY"))),
            [
                "HTTPS_PROXY",
                "HTTP_PROXY",
                "NO_PROXY",
                "PIP_PROXY",
                "PIP_X",
                "UV_X",
                "UV_http_proxy",
                "http_proxy",
                "https_proxy",
                "no_proxy"
            ]
        );
        assert_eq!(
            names(&decided(&rows, true, None)),
            ["PIP_KEY", "PIP_X", "UV_X"]
        );
    }

    #[test]
    fn a_secret_that_cannot_be_hidden_is_short_or_withheld() {
        let short = decided(&[("https_proxy", "http://user:pw@h")], false, None);
        assert_eq!(names(&short), ["https_proxy"]);
        assert!(short.short && !short.withheld);
        // An ordinary word of this program is reserved.
        let reserved = decided(&[("PIP_INDEX_URL", "http://u:run_start@h")], false, None);
        assert!(names(&reserved).is_empty());
        assert!(!reserved.short && reserved.withheld);
        // A variable that is held back gives no word about a short secret.
        let both = [("PIP_X", "http://u:run_start@h http://u:pw@h")];
        let both = decided(&both, false, None);
        assert!(!both.short && both.withheld);
        // A catalog that does not hold the secret, as a full one.
        let row = [("https_proxy".into(), "http://u:madeup-pw1@h".into())];
        let full = decide_with(row.into_iter(), false, None, &SecretCatalog::new());
        assert!(names(&full).is_empty() && full.withheld);
        let hidden = decided(&[("https_proxy", "http://u:madeup-pw1@h")], false, None);
        assert!(!hidden.short && !hidden.withheld);
        assert!(!format!("{hidden:?}").contains("madeup-pw1"));
    }

    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_utf8_is_withheld() {
        use std::os::unix::ffi::OsStringExt as _;
        let row = [("PIP_X".into(), OsString::from_vec(vec![b'a', 0xff]))];
        let decision = decide_with(row.into_iter(), false, None, &SecretCatalog::new());
        assert!(decision.names.is_empty() && decision.withheld);
    }

    #[test]
    fn nothing_passes_without_a_stored_decision() {
        let _guard = super::super::install_scope_only(Some(WorkspaceScopeArg::Container));
        assert!(!passes("http_proxy"));
        assert!(secrets().is_empty() && warnings().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_adapter_gets_its_own_environment_only() {
        crate::cli_pack::tests::own_process::run_with_env(
            "tools::workspace_scope::env::tests::an_adapter_gets_its_own_environment_only",
            || {
                use crate::planner::artifact_contract_checks::process::{Launch, run};
                let decision = decided(&[("https_proxy", "1"), ("PIP_X", "1")], false, None);
                let _guard = super::super::install_scope_only(Some(WorkspaceScopeArg::Container));
                super::super::STATE.with(|state| {
                    state.borrow_mut().passed_env = Some(Arc::new(decision));
                });
                let folder = std::env::temp_dir();
                let mut shell = std::process::Command::new("/bin/sh");
                shell
                    .args(["-c", "export -p"])
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                let child = crate::bounded_process::run_with_timeout(
                    &mut shell,
                    std::time::Duration::from_secs(30),
                );
                let child = String::from_utf8(child.unwrap().stdout).unwrap();
                let launch = Launch {
                    executable: "/bin/sh".into(),
                    args: vec!["-c".into(), "export -p".into()],
                    cwd: folder.clone(),
                    tool_root: folder,
                    stdin: Vec::new(),
                    timeout: std::time::Duration::from_secs(30),
                    max_stream_bytes: 65_536,
                };
                let adapter = run(&launch, || false).unwrap();
                let adapter = String::from_utf8(adapter.stdout).unwrap();
                assert!(adapter.contains("LANG="), "{adapter}");
                for name in ["https_proxy=", "PIP_X="] {
                    assert!(child.contains(name), "{child}");
                    assert!(!adapter.contains(name), "{adapter}");
                }
            },
            &[("https_proxy", "1"), ("PIP_X", "1")],
            &[],
        );
    }

    #[test]
    fn sources_that_fill_the_catalog_come_before_the_variables() {
        crate::cli_pack::tests::own_process::run_with_env(
            "tools::workspace_scope::env::tests::sources_that_fill_the_catalog_come_before_the_variables",
            || {
                let scope = Some(WorkspaceScopeArg::Container);
                let mut sources = SecretCatalog::new();
                for at in 0..sensitive_data::MAX_CATALOG_VALUES {
                    sources.register(&format!("madeup-source-{at:05}"));
                }
                config_staging::begin();
                stage(scope, false);
                assert!(config_staging::take().contains("madeup-pw1"));
                config_staging::begin();
                stage(scope, false);
                assert!(stage_sources(scope, false, &sources).is_ok());
                let staged = config_staging::take();
                assert_eq!(staged.values().len(), sensitive_data::MAX_CATALOG_VALUES);
                assert!(!staged.contains("madeup-pw1"));
            },
            &[("https_proxy", "http://u:madeup-pw1@h")],
            &[],
        );
    }
}
