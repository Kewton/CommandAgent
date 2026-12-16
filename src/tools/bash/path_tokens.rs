//! Shell word boundaries for confinement, without executing shell expansions.
//!
//! [`read_words`] splits command text into words the way the shell lexes them,
//! keeping quotes, escapes, and adjacent word pieces so a candidate's literal
//! spelling survives. It records, per word, whether an executed expansion
//! (`$…`, `` `…` ``) or a glob/brace metacharacter is present, without running
//! any of them. The read-path judge in [`super::read_guard`] consumes the
//! metadata: a static word is a candidate, a supported glob/brace is expanded by
//! the existing write-side proof, and a word whose value cannot be determined is
//! refused. This module never returns a *result*; it only classifies.

/// Whether a carriage return separates words or is an ordinary word character
/// (Issue #613). Bash reads a space, a tab, and a newline as word separators and
/// keeps a carriage return inside the word, so the same text has two readings:
/// the historical one that treats `\r` as a separator and might miss an outward
/// symlink whose name holds a `\r`, and the shell-faithful one that keeps it.
/// The guard judges a command with both readings and refuses or recognizes when
/// either does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrMode {
    /// A carriage return separates words (the historical reading).
    Separator,
    /// A carriage return is an ordinary word character, as Bash reads it.
    WordChar,
}

/// One shell word with the metadata the read-path judge needs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Word {
    /// The word's literal text with quotes removed, escapes resolved, and
    /// adjacent quoted/unquoted pieces concatenated, matching the shell's word
    /// construction for the parts it does not expand.
    pub text: String,
    /// An executed expansion is present: an unquoted or double-quoted `$…` or
    /// `` `…` `` that the shell expands before running the command.
    pub dynamic: bool,
    /// Every executed expansion in the word is a simple `$NAME` / `${NAME}`
    /// reference. Command substitution, arithmetic, parameter operators, and
    /// special parameters clear it.
    pub simple_variable: bool,
    /// An unquoted glob or brace metacharacter (`* ? [ { }`) is present, so the
    /// shell may expand the word to a different set of names.
    pub glob: bool,
    /// A glob or brace metacharacter (`* ? [ ] { } ,`) is present but was
    /// quoted or escaped, so the shell keeps it literal. When such a word also
    /// carries an executed glob or brace, the two cannot be told apart after
    /// `text` drops the quoting, and the expansion proof would read a different
    /// set than the shell (Issue #582 review blocker).
    pub quoted_glob: bool,
    /// Some part of the word was quoted or escaped (Issue #930). A command name
    /// spelled this way is not the bare program name the argument-role table
    /// names.
    pub quoted: bool,
    /// An unquoted, unescaped `~` is present, which the shell may expand to a
    /// home directory (Issue #930).
    pub tilde: bool,
}

impl Word {
    fn start() -> Self {
        Word {
            text: String::new(),
            dynamic: false,
            simple_variable: true,
            glob: false,
            quoted_glob: false,
            quoted: false,
            tilde: false,
        }
    }
}

/// The shell operator in front of a segment (Issue #930). [`read_segments`]
/// splits at the same characters as before; this records which operator did,
/// so the argument-role leaf can tell a command from a redirect target and a
/// pipeline from a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Opener {
    /// The first segment of the text.
    Start,
    /// `;`, `;;`, `&&`, `||`, a newline, or a separating carriage return.
    List,
    /// A lone `&` that puts the previous command in the background.
    Background,
    /// A lone `|`, or the `&` of `|&`.
    Pipe,
    /// `<`: the segment starts with an input redirect target.
    Input,
    /// `>`: the segment starts with an output redirect target.
    Output,
    /// The `&` of `>&`, `<&`, or `&>`: a descriptor or combined redirect.
    Duplicate,
    /// `(` or `)`.
    Group,
}

/// One segment of [`read_segments`]: the words between two shell operators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Segment {
    pub words: Vec<Word>,
    /// The operator in front of the segment.
    pub opener: Opener,
    /// The last word ended at the closing operator with no blank in between
    /// (`2>`), so a numeric last word names a file descriptor.
    pub glued_close: bool,
}

/// Split a command into segments of words, tracking shell expansions without
/// running them. Returns `None` when the quoting cannot be read (an unterminated
/// quote), so the caller fails closed. This is the projection of
/// [`read_segments`] the existing word tests pin.
#[cfg(test)]
pub(super) fn read_words(command: &str, cr_mode: CrMode) -> Option<Vec<Vec<Word>>> {
    read_segments(command, cr_mode)
        .map(|segments| segments.into_iter().map(|segment| segment.words).collect())
}

/// Split a command into segments of words exactly as [`read_words`] does, and
/// record the operator in front of each segment (Issue #930).
pub(super) fn read_segments(command: &str, cr_mode: CrMode) -> Option<Vec<Segment>> {
    let chars: Vec<char> = command.chars().collect();
    let mut segments: Vec<Segment> = Vec::new();
    let mut opener = Opener::Start;
    let mut words: Vec<Word> = Vec::new();
    let mut word = Word::start();
    let mut has_word = false;
    let mut quote: Option<char> = None;
    let mut index = 0usize;

    while index < chars.len() {
        let ch = chars[index];
        if let Some(open) = quote {
            match (open, ch) {
                ('\'', '\'') => {
                    quote = None;
                    has_word = true;
                    index += 1;
                }
                ('\'', _) => {
                    if is_glob_brace_meta(ch) {
                        word.quoted_glob = true;
                    }
                    word.text.push(ch);
                    index += 1;
                }
                ('"', '"') => {
                    quote = None;
                    has_word = true;
                    index += 1;
                }
                ('"', '\\') => {
                    // Inside double quotes Bash only removes a backslash before
                    // `$`, `` ` ``, `"`, `\`, or newline.
                    if let Some(next) = chars.get(index + 1).copied() {
                        if next == '\n' {
                            index += 2;
                        } else {
                            if is_glob_brace_meta(next) {
                                word.quoted_glob = true;
                            }
                            if matches!(next, '$' | '`' | '"' | '\\') {
                                word.text.push(next);
                            } else {
                                word.text.push('\\');
                                word.text.push(next);
                            }
                            index += 2;
                        }
                    } else {
                        word.text.push('\\');
                        index += 1;
                    }
                }
                ('"', '$') | ('"', '`') => {
                    index = consume_expansion(&chars, index, &mut word);
                    has_word = true;
                }
                ('"', _) => {
                    if is_glob_brace_meta(ch) {
                        word.quoted_glob = true;
                    }
                    word.text.push(ch);
                    index += 1;
                }
                _ => unreachable!("quote state is single or double only"),
            }
            continue;
        }
        match ch {
            '\'' => {
                quote = Some('\'');
                has_word = true;
                word.quoted = true;
                index += 1;
            }
            '"' => {
                quote = Some('"');
                has_word = true;
                word.quoted = true;
                index += 1;
            }
            '\\' => {
                word.quoted = true;
                if let Some(next) = chars.get(index + 1).copied() {
                    if next != '\n' {
                        if is_glob_brace_meta(next) {
                            word.quoted_glob = true;
                        }
                        word.text.push(next);
                    }
                    index += 2;
                } else {
                    word.text.push('\\');
                    index += 1;
                }
                has_word = true;
            }
            '$' | '`' => {
                index = consume_expansion(&chars, index, &mut word);
                has_word = true;
            }
            '*' | '?' | '[' | '{' | '}' => {
                word.glob = true;
                word.text.push(ch);
                has_word = true;
                index += 1;
            }
            ';' | '|' | '&' | '<' | '>' | '(' | ')' | '\n' | '\r'
                if cr_mode == CrMode::Separator || ch != '\r' =>
            {
                let glued_close = has_word;
                flush(&mut words, &mut word, &mut has_word);
                let doubled = matches!(ch, ';' | '|' | '&') && chars.get(index + 1) == Some(&ch);
                let next_opener = opener_for(&chars, index, doubled);
                if doubled {
                    index += 1;
                }
                segments.push(Segment {
                    words: std::mem::take(&mut words),
                    opener,
                    glued_close,
                });
                opener = next_opener;
                index += 1;
            }
            // Only the shell's default word separators end a word: a space and a
            // tab (the newline is handled above; a carriage return is a separator
            // only in [`CrMode::Separator`] and reaches the `other` arm in
            // [`CrMode::WordChar`]). Every other Unicode whitespace — an
            // ideographic space, a no-break space — is an ordinary character of
            // the word, which is what the shell reads (Issue #603 design 2).
            ' ' | '\t' => {
                flush(&mut words, &mut word, &mut has_word);
                index += 1;
            }
            other => {
                if other == '~' {
                    word.tilde = true;
                }
                word.text.push(other);
                has_word = true;
                index += 1;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    flush(&mut words, &mut word, &mut has_word);
    segments.push(Segment {
        words,
        opener,
        glued_close: false,
    });
    Some(segments)
}

/// The opener of the segment after the operator at `index` (Issue #930).
fn opener_for(chars: &[char], index: usize, doubled: bool) -> Opener {
    let previous = index.checked_sub(1).and_then(|at| chars.get(at)).copied();
    match chars[index] {
        ';' | '\n' | '\r' => Opener::List,
        '|' | '&' if doubled => Opener::List,
        '|' => Opener::Pipe,
        '&' if matches!(previous, Some('<' | '>')) || chars.get(index + 1) == Some(&'>') => {
            Opener::Duplicate
        }
        '&' if previous == Some('|') => Opener::Pipe,
        '&' => Opener::Background,
        '<' => Opener::Input,
        '>' => Opener::Output,
        _ => Opener::Group,
    }
}

fn flush(words: &mut Vec<Word>, word: &mut Word, has_word: &mut bool) {
    if *has_word {
        words.push(std::mem::take(word));
        *word = Word::start();
        *has_word = false;
    }
}

/// Consume one executed expansion starting at `index` (a `$` or a backtick),
/// appending its raw spelling to `word.text` and returning the index past it.
/// A `$` that does not introduce an expansion is a literal character.
fn consume_expansion(chars: &[char], index: usize, word: &mut Word) -> usize {
    let ch = chars[index];
    if ch == '`' {
        word.dynamic = true;
        word.simple_variable = false;
        let mut cursor = index + 1;
        while cursor < chars.len() {
            if chars[cursor] == '\\' && cursor + 1 < chars.len() {
                cursor += 2;
                continue;
            }
            if chars[cursor] == '`' {
                return cursor + 1;
            }
            cursor += 1;
        }
        return cursor;
    }
    // ch == '$'
    let Some(next) = chars.get(index + 1).copied() else {
        word.text.push('$');
        return index + 1;
    };
    match next {
        '{' => {
            let close = matching_brace(chars, index + 1).unwrap_or(chars.len() - 1);
            // An unclosed `${` at the end of the line leaves `close` one before
            // the content start. The expansion still runs to the end of the
            // line, and its empty content is not an identifier, so the word
            // keeps the dynamic, non-simple classification the closed `${}`
            // gets; no path is admitted that a closed expansion refuses
            // (Issue #1390).
            let content_end = close.max(index + 2);
            let content: String = chars[index + 2..content_end].iter().collect();
            word.dynamic = true;
            if !is_identifier(&content) {
                word.simple_variable = false;
            }
            for ch in &chars[index..=close.min(chars.len() - 1)] {
                word.text.push(*ch);
            }
            close + 1
        }
        '(' => {
            word.dynamic = true;
            word.simple_variable = false;
            let close = matching_paren(chars, index + 1).unwrap_or(chars.len() - 1);
            for ch in &chars[index..=close] {
                word.text.push(*ch);
            }
            close + 1
        }
        c if is_identifier_start(c) => {
            let mut cursor = index + 1;
            while cursor < chars.len() && is_identifier_continue(chars[cursor]) {
                cursor += 1;
            }
            word.dynamic = true;
            for ch in &chars[index..cursor] {
                word.text.push(*ch);
            }
            cursor
        }
        '?' => {
            // `$?` is the exit status. A simple echo may display it, so keep the
            // word "simple"; every other special parameter and arithmetic
            // expansion still clears the flag (Issue #582 review, false
            // rejection of `echo "EXIT_CODE=$?"`).
            word.dynamic = true;
            for ch in &chars[index..=index + 1] {
                word.text.push(*ch);
            }
            index + 2
        }
        c if c.is_ascii_digit() || matches!(c, '@' | '*' | '#' | '$' | '!' | '-') => {
            word.dynamic = true;
            word.simple_variable = false;
            for ch in &chars[index..=index + 1] {
                word.text.push(*ch);
            }
            index + 2
        }
        _ => {
            // A `$` that does not start an expansion is an ordinary character.
            word.text.push('$');
            index + 1
        }
    }
}

fn matching_brace(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut cursor = open;
    while cursor < chars.len() {
        match chars[cursor] {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(cursor);
                }
            }
            _ => {}
        }
        cursor += 1;
    }
    None
}

fn matching_paren(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut cursor = open;
    let mut quote: Option<char> = None;
    while cursor < chars.len() {
        let ch = chars[cursor];
        if let Some(open_quote) = quote {
            if ch == '\\' && open_quote == '"' {
                cursor += 2;
                continue;
            }
            if ch == open_quote {
                quote = None;
            }
            cursor += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(cursor);
                }
            }
            _ => {}
        }
        cursor += 1;
    }
    None
}

fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_identifier_start(first) && chars.all(is_identifier_continue)
}

fn is_identifier_start(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphabetic()
}

fn is_identifier_continue(ch: char) -> bool {
    ch == '_' || ch.is_ascii_alphanumeric()
}

/// Whether a character is a glob or brace metacharacter whose quoting the word
/// text cannot preserve.
fn is_glob_brace_meta(ch: char) -> bool {
    matches!(ch, '*' | '?' | '[' | ']' | '{' | '}' | ',')
}

/// Whether a static word names a literal path: it holds a `/` and no character
/// the shell reads as an operator, expansion, or quote.
pub(super) fn is_literal_path(word: &str) -> bool {
    word.contains('/')
        && !word.chars().any(|ch| {
            // Multiword arguments may themselves be executable programs, such
            // as sh -c payloads. Keep their conservative embedded inspection.
            ch.is_whitespace() || matches!(
                ch,
                '\'' | '"' | '`' | '$' | ';' | '|' | '&' | '<' | '>' | '(' | ')' | '=' | ':'
                    | '\\' | '\n' | '\r'
            )
        })
        // Brackets within a path component are ordinary filename characters.
        // A slash *inside* brackets may instead be an embedded absolute path,
        // such as an interpreter's list expression; retain that inspection.
        && word.split('/').all(|component| {
            component.chars().filter(|ch| *ch == '[').count()
                == component.chars().filter(|ch| *ch == ']').count()
        })
}

/// Whether a word names a static literal path once its interior whitespace is
/// removed (Issue #603). A word that still carries whitespace after
/// [`read_words`] ran was quoted or escaped into a single word, so its literal
/// spelling — not the split of its pieces — is the path. The same condition
/// judges the right-hand side of a `=` argument. The existing
/// [`is_literal_path`] is left unchanged, so the conservative multiword-argument
/// inspection still applies where it did.
pub(super) fn is_literal_path_allowing_whitespace(value: &str) -> bool {
    let stripped: String = value.chars().filter(|ch| !ch.is_whitespace()).collect();
    is_literal_path(&stripped)
}

/// Whether the word carries a glob or brace metacharacter the shell may expand.
pub(super) fn contains_glob_or_brace(value: &str) -> bool {
    value.chars().any(|ch| matches!(ch, '*' | '?' | '[' | '{'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The historical reading, where a carriage return separates words.
    fn read_words(command: &str) -> Option<Vec<Vec<Word>>> {
        super::read_words(command, CrMode::Separator)
    }

    fn words(command: &str) -> Vec<String> {
        read_words(command)
            .unwrap_or_else(|| panic!("expected readable words: {command}"))
            .into_iter()
            .flatten()
            .map(|word| word.text)
            .collect()
    }

    #[test]
    fn keeps_relative_routes_as_single_words() {
        for command in [
            r#"cat "src/app/api/expenses/[id]/route.ts""#,
            r"cat src/app/api/expenses/\[id\]/route.ts",
            r#"cat src/app/api/expenses/'[id]'"/approve/route.ts""#,
            r#"cat 'src/app/api/expenses/[id]/reject/route.ts'"#,
        ] {
            let parsed = words(command);
            let route = parsed
                .get(1)
                .unwrap_or_else(|| panic!("{command}: {parsed:?}"));
            assert!(route.starts_with("src/"), "{command}: {parsed:?}");
            assert!(route.ends_with("/route.ts"), "{command}: {parsed:?}");
            assert!(!route.starts_with('/'), "{command}: {parsed:?}");
        }
    }

    #[test]
    fn splits_only_unquoted_unescaped_shell_operators() {
        assert_eq!(
            read_words(r#"cat '/dev/null;' /dev/null\; "/outside/[id]/file""#)
                .unwrap()
                .into_iter()
                .flatten()
                .map(|word| word.text)
                .collect::<Vec<_>>(),
            ["cat", "/dev/null;", "/dev/null;", "/outside/[id]/file"]
        );
    }

    #[test]
    fn preserves_quote_concatenation_and_shell_escape_rules() {
        assert_eq!(
            words("cat /ou\"tside\"/file /out\\side/other /out\\\nside/last"),
            ["cat", "/outside/file", "/outside/other", "/outside/last"]
        );
        assert_eq!(
            words(r#"cat "src/\[id\]/file" 'src/\[id\]/file'"#),
            ["cat", r"src/\[id\]/file", r"src/\[id\]/file"]
        );
    }

    #[test]
    fn marks_executed_expansions_and_literal_dollars() {
        let simple = &read_words("echo $HOME").unwrap()[0][1];
        assert!(simple.dynamic && simple.simple_variable);

        let braced = &read_words("echo ${HOME}").unwrap()[0][1];
        assert!(braced.dynamic && braced.simple_variable);

        let operator = &read_words("echo ${x:-y}").unwrap()[0][1];
        assert!(operator.dynamic && !operator.simple_variable);

        let arithmetic = &read_words("echo $((1+2))").unwrap()[0][1];
        assert!(arithmetic.dynamic && !arithmetic.simple_variable);

        let substitution = &read_words("echo $(x)").unwrap()[0][1];
        assert!(substitution.dynamic && !substitution.simple_variable);

        let backtick = &read_words("echo `x`").unwrap()[0][1];
        assert!(backtick.dynamic && !backtick.simple_variable);

        // A `$` that does not start an expansion is a literal character, so the
        // ANSI-C introducer inside double quotes stays a plain word.
        let literal = &read_words(r#"echo "$'x'""#).unwrap()[0][1];
        assert!(!literal.dynamic);
        assert_eq!(literal.text, "$'x'");

        let escaped = &read_words(r#"echo "\$(echo x)""#).unwrap()[0][1];
        assert!(!escaped.dynamic);
    }

    #[test]
    fn marks_only_unquoted_glob_and_brace_metacharacters() {
        assert!(read_words("cat lin*/secret").unwrap()[0][1].glob);
        assert!(read_words("cat *.txt").unwrap()[0][1].glob);
        assert!(read_words("cat {a,b}.rs").unwrap()[0][1].glob);
        // Brackets inside quotes are ordinary filename characters.
        assert!(!read_words(r#"cat "src/[id]/route.ts""#).unwrap()[0][1].glob);
        assert!(read_words("cat src/[id]/route.ts").unwrap()[0][1].glob);
        // An escaped metacharacter is literal.
        assert!(!read_words(r"cat src/\[id\]/route.ts").unwrap()[0][1].glob);
    }

    #[test]
    fn rejects_unreadable_quoting() {
        assert!(read_words("cat 'unterminated").is_none());
        assert!(read_words("cat \"unterminated").is_none());
    }

    #[test]
    fn literal_path_table() {
        assert!(is_literal_path("src/app/[id]/route.ts"));
        assert!(is_literal_path("sub/link/secret"));
        assert!(!is_literal_path("secret"));
        assert!(!is_literal_path("FILE=/outside/file"));
        assert!(!is_literal_path("sh -c /outside/file"));
    }

    /// The shell separates words on a space, a tab, and a newline only. An
    /// ideographic space and a no-break space stay inside the word, so a name
    /// Bash reads as one word is judged as one word (Issue #603 design 2).
    #[test]
    fn splits_only_space_tab_and_newline() {
        assert_eq!(
            words("cat sub/wide\u{3000}link/secret"),
            ["cat", "sub/wide\u{3000}link/secret"]
        );
        assert_eq!(
            words("cat sub/nb\u{a0}link/secret"),
            ["cat", "sub/nb\u{a0}link/secret"]
        );
        assert_eq!(words("cat a\tb"), ["cat", "a", "b"]);
        assert_eq!(words("cat a\nb"), ["cat", "a", "b"]);
    }

    /// Issue #613: Bash keeps a carriage return inside the word. The
    /// `WordChar` reading reproduces that, while `Separator` keeps the historical
    /// split. A newline still ends the word in both readings.
    #[test]
    fn carriage_return_word_reading_table() {
        let word_char = |command: &str| {
            super::read_words(command, CrMode::WordChar)
                .unwrap_or_else(|| panic!("expected readable words: {command}"))
                .into_iter()
                .flatten()
                .map(|word| word.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(word_char("cat lfcr\r"), ["cat", "lfcr\r"]);
        assert_eq!(word_char("cat a\rb"), ["cat", "a\rb"]);
        assert_eq!(word_char("cat a\r\nb"), ["cat", "a\r", "b"]);
        assert_eq!(words("cat a\rb"), ["cat", "a", "b"]);
    }

    /// The whitespace-allowing form accepts a quoted or escaped single word and a
    /// `=` right-hand side, but still refuses a multiword program, an option, and
    /// an assignment (Issue #603 designs 1 and 3).
    #[test]
    fn literal_path_allowing_whitespace_table() {
        assert!(is_literal_path_allowing_whitespace("sub/space link/secret"));
        assert!(is_literal_path_allowing_whitespace(
            "sub/wide\u{3000}link/secret"
        ));
        assert!(is_literal_path_allowing_whitespace(
            "sub/nb\u{a0}link/secret"
        ));
        assert!(is_literal_path_allowing_whitespace("sub/link/secret"));
        assert!(!is_literal_path_allowing_whitespace("cat a.txt"));
        assert!(!is_literal_path_allowing_whitespace("--features=gui"));
        assert!(!is_literal_path_allowing_whitespace("FILE=/outside/file"));
    }

    /// Exact tokenization of the shapes whose read refusal depends on one line
    /// of the splitter. Removing the double-quoted dynamic arm, mis-advancing a
    /// backslash index, or dropping a character after a separator all change
    /// these word lists, so each mutation turns one assertion red even when a
    /// desynced quote would still refuse the whole command downstream.
    #[test]
    fn keeps_expansions_and_escapes_whole() {
        // A `$`/backtick inside double quotes is an executed expansion.
        let quoted = read_words(r#"cat "$FILE""#).unwrap();
        assert_eq!(quoted[0][0].text, "cat");
        assert_eq!(quoted[0][1].text, "$FILE");
        assert!(quoted[0][1].dynamic && quoted[0][1].simple_variable);

        let substitution = read_words(r#"cat "a$(x)b""#).unwrap();
        assert_eq!(substitution[0][1].text, "a$(x)b");
        assert!(substitution[0][1].dynamic && !substitution[0][1].simple_variable);

        let operator = read_words(r#"cat "${x:-y}""#).unwrap();
        assert!(operator[0][1].dynamic && !operator[0][1].simple_variable);

        // A backslash inside double quotes (`\$`, `\"`, `\\`, `\`+newline).
        assert_eq!(
            words(r#"cat "a\$b" sub/link/secret"#),
            ["cat", "a$b", "sub/link/secret"]
        );
        assert_eq!(
            words(r#"cat "a\"b" sub/link/secret"#),
            ["cat", "a\"b", "sub/link/secret"]
        );
        assert_eq!(
            words("cat \"a\\\nb\" sub/link/secret"),
            ["cat", "ab", "sub/link/secret"]
        );
        assert_eq!(
            words(r#"cat "a\\b" sub/link/secret"#),
            ["cat", r"a\b", "sub/link/secret"]
        );

        // A backslash outside quotes.
        assert_eq!(words(r"cat sub/li\nk/secret"), ["cat", "sub/link/secret"]);
        assert_eq!(
            words(r"cat a\b sub/link/secret"),
            ["cat", "ab", "sub/link/secret"]
        );
        assert_eq!(words(r"cat sub/link\/secret"), ["cat", "sub/link/secret"]);

        // A separator with no following space must not drop a character.
        assert_eq!(words("true;../secret"), ["true", "../secret"]);
        assert_eq!(words("true&&../secret"), ["true", "../secret"]);
        assert_eq!(words("true||../secret"), ["true", "../secret"]);
        assert_eq!(words("true;/outside/x"), ["true", "/outside/x"]);
    }
}
