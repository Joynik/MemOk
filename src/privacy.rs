// Preserve source line numbers. An unclosed private block hides the remainder.
fn strip_blocks(text: String) -> String {
    if !text.contains("<private>") {
        return text;
    }
    let mut result = String::new();
    let mut depth = 0usize;
    let mut rest = text.as_str();
    while let Some(i) = rest.find('<') {
        let (part, tail) = rest.split_at(i);
        if depth == 0 {
            result.push_str(part)
        } else {
            result.extend(part.chars().filter(|c| *c == '\n'))
        }
        if let Some(s) = tail.strip_prefix("<private>") {
            depth += 1;
            rest = s
        } else if depth > 0
            && let Some(s) = tail.strip_prefix("</private>")
        {
            depth -= 1;
            rest = s
        } else {
            if depth == 0 {
                result.push('<')
            }
            rest = &tail[1..]
        }
    }
    if depth == 0 {
        result.push_str(rest)
    }
    result
}

// Allocate a second buffer only when a credential is actually found.
pub fn public_text(text: String) -> String {
    let text = strip_blocks(text);
    if !sensitive(&text) {
        return text;
    }
    let mut output = String::new();
    let mut offset = 0;
    let mut key_block = false;
    for raw in text.split_inclusive('\n') {
        let marker = raw.contains("PRIVATE KEY-----");
        if marker && raw.contains("BEGIN ") {
            key_block = true
        }
        if key_block || sensitive(raw) {
            let start = raw.as_ptr() as usize - text.as_ptr() as usize;
            output.push_str(&text[offset..start]);
            if raw.ends_with('\n') {
                output.push('\n')
            }
            offset = start + raw.len();
        }
        if marker && raw.contains("END ") {
            key_block = false
        }
    }
    if offset == 0 {
        return text;
    }
    output.push_str(&text[offset..]);
    output
}

// A single scan of a clean note avoids allocating and lowercasing every line.
pub fn sensitive(text: &str) -> bool {
    static SECRET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i:<private>|private key-----|bearer[ \t]+|ghp_|github_pat_|xoxb-|",
            r"(?:^|[^a-z0-9-])(?:sk-[a-z0-9_-]{13,}|akia[a-z0-9-]{12,})|",
            r#"(?:password|passwd|пароль|api[_-]?key|secret|token)[ \t"']*[:=])"#,
        ))
        .expect("static credential pattern")
    });
    SECRET.is_match(text)
}

#[test]
fn credential_checks_are_independent_of_surrounding_punctuation() {
    for value in [
        "BEARER sample",
        "bEaReR\ttest",
        "ПАРОЛЬ = пример",
        "api_key: x",
        "token='test'",
    ] {
        assert!(sensitive(value));
        assert_eq!(public_text(format!("ok\n{value}\nend")), "ok\n\nend");
    }
}

#[test]
fn nested_and_unclosed_private_blocks_do_not_leak() {
    let body = "public\n<private>one\n<private>two</private>three</private>\nend<private>four";
    assert_eq!(public_text(body.into()), "public\n\n\nend");
    assert!(sensitive("Decision: password = hidden"));
    assert!(!sensitive("task-list"));
    assert_eq!(
        public_text("before\npassword: example\nafter".into()),
        "before\n\nafter"
    );
}
