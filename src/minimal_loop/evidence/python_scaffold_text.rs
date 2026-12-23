const DOCUMENTATION_KEYWORDS: &[&str] = &["help", "description", "epilog", "usage", "short_help"];

struct StringLiteral {
    prefix_len: usize,
    quote: char,
    triple: bool,
    f_string: bool,
    bytes: bool,
}

pub(super) fn non_documentation_text(content: &str) -> Option<String> {
    let chars: Vec<char> = content.chars().collect();
    let mut out = String::with_capacity(content.len());
    let mut brackets: Vec<char> = Vec::new();
    let mut at_statement_start = true;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        match ch {
            '\n' => {
                out.push('\n');
                i += 1;
                if brackets.is_empty() {
                    at_statement_start = true;
                }
            }
            '\\' if chars.get(i + 1) == Some(&'\n') => {
                out.push('\\');
                out.push('\n');
                i += 2;
            }
            ' ' | '\t' | '\r' | '\x0c' => {
                out.push(ch);
                i += 1;
            }
            '#' => {
                i += 1;
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                out.push(' ');
            }
            '(' | '[' | '{' => {
                brackets.push(ch);
                at_statement_start = false;
                out.push(ch);
                i += 1;
            }
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if brackets.pop() != Some(expected) {
                    return None;
                }
                at_statement_start = false;
                out.push(ch);
                i += 1;
            }
            ';' => {
                out.push(';');
                i += 1;
                if brackets.is_empty() {
                    at_statement_start = true;
                }
            }
            _ => {
                if let Some(literal) = python_string_start(&chars, i) {
                    let end = scan_python_string(&chars, i, &literal)?;
                    if at_statement_start
                        && brackets.is_empty()
                        && !literal.f_string
                        && !literal.bytes
                        && let Some(stop) = docstring_statement_end(&chars, end)?
                    {
                        i = stop;
                        continue;
                    }
                    out.extend(&chars[i..end]);
                    at_statement_start = false;
                    i = end;
                    continue;
                }
                if is_identifier_start(ch) {
                    let mut ident_end = i + 1;
                    while ident_end < chars.len() && is_identifier_continue(chars[ident_end]) {
                        ident_end += 1;
                    }
                    let ident: String = chars[i..ident_end].iter().collect();
                    out.push_str(&ident);
                    let mut next = ident_end;
                    if DOCUMENTATION_KEYWORDS.contains(&ident.as_str())
                        && is_call_argument_position(&chars, i)
                    {
                        let equals = skip_inline_ws_and_comments(&chars, ident_end);
                        if chars.get(equals) == Some(&'=') && chars.get(equals + 1) != Some(&'=') {
                            let value_ws = skip_inline_ws_and_comments(&chars, equals + 1);
                            if let Some(literal) = python_string_start(&chars, value_ws)
                                && !literal.f_string
                                && !literal.bytes
                            {
                                let end = scan_python_string(&chars, value_ws, &literal)?;
                                out.extend(&chars[ident_end..value_ws]);
                                next = skip_adjacent_doc_strings(&chars, end)?;
                            }
                        }
                    }
                    at_statement_start = false;
                    i = next;
                    continue;
                }
                out.push(ch);
                at_statement_start = false;
                i += 1;
            }
        }
    }
    brackets.is_empty().then_some(out)
}

fn is_identifier_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_identifier_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn is_call_argument_position(chars: &[char], ident_start: usize) -> bool {
    let mut i = ident_start;
    while i > 0 {
        i -= 1;
        match chars[i] {
            ' ' | '\t' | '\r' | '\n' | '\x0c' => continue,
            '(' | ',' => return true,
            _ => return false,
        }
    }
    false
}

fn python_string_start(chars: &[char], i: usize) -> Option<StringLiteral> {
    let first = *chars.get(i)?;
    let (prefix_len, f_string, bytes) = if first == '"' || first == '\'' {
        (0, false, false)
    } else {
        if i > 0 && is_identifier_continue(chars[i - 1]) {
            return None;
        }
        let lower_first = first.to_ascii_lowercase();
        let lower_second = chars.get(i + 1).map(|ch| ch.to_ascii_lowercase());
        let (prefix_len, f_string, bytes) = match (lower_first, lower_second) {
            ('r', Some('b')) | ('b', Some('r')) => (2, false, true),
            ('r', Some('f')) | ('f', Some('r')) => (2, true, false),
            ('r', _) | ('u', _) => (1, false, false),
            ('f', _) => (1, true, false),
            ('b', _) => (1, false, true),
            _ => return None,
        };
        if !matches!(chars.get(i + prefix_len), Some('"') | Some('\'')) {
            return None;
        }
        (prefix_len, f_string, bytes)
    };
    let quote = chars[i + prefix_len];
    let triple = chars.get(i + prefix_len + 1) == Some(&quote)
        && chars.get(i + prefix_len + 2) == Some(&quote);
    Some(StringLiteral {
        prefix_len,
        quote,
        triple,
        f_string,
        bytes,
    })
}

fn scan_python_string(chars: &[char], start: usize, literal: &StringLiteral) -> Option<usize> {
    let quote_start = start + literal.prefix_len;
    if literal.f_string {
        return scan_f_string(chars, quote_start, literal.quote, literal.triple);
    }
    let mut i = quote_start + if literal.triple { 3 } else { 1 };
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' {
            if i + 1 >= chars.len() {
                return None;
            }
            i += 2;
            continue;
        }
        if ch == literal.quote {
            if literal.triple {
                if chars.get(i + 1) == Some(&literal.quote)
                    && chars.get(i + 2) == Some(&literal.quote)
                {
                    return Some(i + 3);
                }
                i += 1;
                continue;
            }
            return Some(i + 1);
        }
        if ch == '\n' && !literal.triple {
            return None;
        }
        i += 1;
    }
    None
}

fn scan_f_string(chars: &[char], quote_start: usize, quote: char, triple: bool) -> Option<usize> {
    let mut i = quote_start + if triple { 3 } else { 1 };
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && !matches!(chars.get(i + 1), Some('{') | Some('}')) {
            if i + 1 >= chars.len() {
                return None;
            }
            i += 2;
            continue;
        }
        if ch == quote {
            if triple {
                if chars.get(i + 1) == Some(&quote) && chars.get(i + 2) == Some(&quote) {
                    return Some(i + 3);
                }
                i += 1;
                continue;
            }
            return Some(i + 1);
        }
        if ch == '\n' && !triple {
            return None;
        }
        if ch == '{' {
            if chars.get(i + 1) == Some(&'{') {
                i += 2;
                continue;
            }
            i = scan_f_expression(chars, i + 1)?;
            continue;
        }
        if ch == '}' {
            if chars.get(i + 1) == Some(&'}') {
                i += 2;
                continue;
            }
            return None;
        }
        i += 1;
    }
    None
}

fn scan_f_expression(chars: &[char], start: usize) -> Option<usize> {
    let mut stack: Vec<char> = vec!['{'];
    let mut i = start;
    while i < chars.len() {
        if let Some(literal) = python_string_start(chars, i) {
            i = scan_python_string(chars, i, &literal)?;
            continue;
        }
        let ch = chars[i];
        match ch {
            '(' | '[' | '{' => {
                stack.push(ch);
                i += 1;
            }
            ')' | ']' | '}' => {
                let expected = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if stack.pop() != Some(expected) {
                    return None;
                }
                i += 1;
                if stack.is_empty() {
                    return Some(i);
                }
            }
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn skip_inline_ws_and_comments(chars: &[char], mut i: usize) -> usize {
    loop {
        while i < chars.len() && matches!(chars[i], ' ' | '\t' | '\r' | '\x0c') {
            i += 1;
        }
        if chars.get(i) == Some(&'#') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        return i;
    }
}

fn skip_adjacent_doc_strings(chars: &[char], mut i: usize) -> Option<usize> {
    loop {
        let candidate = skip_inline_ws_and_comments(chars, i);
        let Some(literal) = python_string_start(chars, candidate) else {
            return Some(i);
        };
        if literal.f_string || literal.bytes {
            return Some(i);
        }
        i = scan_python_string(chars, candidate, &literal)?;
    }
}

fn docstring_statement_end(chars: &[char], end: usize) -> Option<Option<usize>> {
    let mut j = skip_adjacent_doc_strings(chars, end)?;
    j = skip_inline_ws_and_comments(chars, j);
    if j >= chars.len() || matches!(chars[j], '\n' | ';') {
        Some(Some(j))
    } else {
        Some(None)
    }
}
