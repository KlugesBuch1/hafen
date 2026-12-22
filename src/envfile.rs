use std::{collections::BTreeMap, fs, io::ErrorKind, ops::Range, path::Path, time::SystemTime};

/// One `KEY=value` of a .env file. Follows the rules docker compose uses.
#[derive(Debug, PartialEq)]
pub struct Var {
    pub key: String,
    pub value: String,
    quote: Option<char>,
    /// Compose fills in a `$VAR`, so the value is shown and written exactly as it is in the file.
    template: bool,
    /// Where the value sits in the file, quotes included.
    span: Range<usize>,
}

/// The .env of an app, None if there is no such file.
pub fn read(folder: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(folder.join(".env")) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("can't read .env: {e}")),
    }
}

/// Backups live next to hafen.toml, in the app folder they could end up in its git repo or image.
pub fn save(
    folder: &Path,
    backups: &Path,
    changes: &BTreeMap<String, String>,
) -> Result<(), String> {
    let old = read(folder)?;
    let mut new = old.clone().unwrap_or_default();
    for (key, value) in changes {
        new = set(&new, key, value)?;
    }
    if let Some(old) = old {
        let time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        fs::create_dir_all(backups)
            .and_then(|_| fs::write(backups.join(format!("{time}.env")), old))
            .map_err(|e| format!("can't back up .env, nothing was changed: {e}"))?;
    }
    fs::write(folder.join(".env"), new).map_err(|e| {
        format!(
            "can't write .env, the old one is in {}: {e}",
            backups.display()
        )
    })
}

/// Lists the variables in file order. If a key is set twice only the last one counts.
pub fn parse(text: &str) -> Result<Vec<Var>, String> {
    let mut vars: Vec<Var> = Vec::new();
    let mut pos = if text.starts_with('\u{feff}') { 3 } else { 0 };
    while let Some(start) = text[pos..].find(|c: char| !c.is_whitespace()) {
        pos += start;
        let line_end = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
        // never put the line itself in an error, it may hold a secret
        let bad = |what: &str| {
            format!(
                ".env line {}: {what}",
                text[..pos].matches('\n').count() + 1
            )
        };
        let line = &text[pos..line_end];
        if line.starts_with('#') {
            pos = line_end;
            continue;
        }
        let Some(separator) = line.find(['=', ':']) else {
            if !valid_key(line.trim_end()) {
                return Err(bad("expected KEY=value"));
            }
            pos = line_end;
            continue;
        };
        let name = &line[..separator];
        let key = name
            .strip_prefix("export")
            .filter(|key| key.starts_with([' ', '\t']))
            .unwrap_or(name)
            .trim();
        if !valid_key(key) {
            return Err(bad("invalid variable name"));
        }
        let after = &line[separator + 1..];
        let start = pos + separator + 1 + (after.len() - after.trim_start().len());
        let quote = text[start..].chars().next().filter(|c| "'\"".contains(*c));
        let (raw, end) = match quote {
            Some(quote) => {
                let len =
                    closing_quote(&text[start + 1..], quote).ok_or(bad("quote is never closed"))?;
                let end = start + 1 + len;
                (&text[start + 1..end], end + 1)
            }
            None => {
                let raw = text[start..line_end.max(start)]
                    .split(" #")
                    .next()
                    .unwrap_or_default()
                    .trim_end();
                (raw, start + raw.len())
            }
        };
        let template = quote != Some('\'') && raw.replace(r"\$", "").contains('$');
        let value = match quote {
            Some(quote) if !template => unquote(raw, quote),
            _ => raw.into(),
        };
        vars.retain(|var| var.key != key);
        vars.push(Var {
            key: key.into(),
            value,
            quote,
            template,
            span: start..end,
        });
        pos = end;
    }
    Ok(vars)
}

/// Changes one value, or adds the key at the end. Everything else stays byte for byte.
pub fn set(text: &str, key: &str, value: &str) -> Result<String, String> {
    if !valid_key(key) {
        return Err(format!("{key:?} is not a valid variable name"));
    }
    let vars = parse(text)?;
    let old = vars.iter().find(|var| var.key == key);
    if old.is_some_and(|var| var.value == value) {
        return Ok(text.into());
    }
    let mut new = text.to_string();
    match old {
        Some(var) => new.replace_range(var.span.clone(), &format_value(value, Some(var))),
        None => {
            let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
            if !new.is_empty() && !new.ends_with('\n') {
                new += newline;
            }
            new += &format!("{key}={}{newline}", format_value(value, None));
        }
    }
    let written = parse(&new)?.into_iter().find(|var| var.key == key);
    if written.is_none_or(|var| var.value != value) {
        return Err(format!(
            "the value of {key} can't be written to a .env file"
        ));
    }
    Ok(new)
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || "_.-[]".contains(c))
}

fn closing_quote(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    text.char_indices().find_map(|(i, c)| {
        let closes = c == quote && !escaped;
        escaped = c == '\\' && !escaped;
        closes.then_some(i)
    })
}

fn unquote(raw: &str, quote: char) -> String {
    if quote == '\'' {
        return raw.replace("\\'", "'");
    }
    let mut value = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            value.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => value.push('\n'),
            Some('r') => value.push('\r'),
            Some('t') => value.push('\t'),
            Some(c @ ('\\' | '"' | '$')) => value.push(c),
            Some(c) => value.extend(['\\', c]),
            None => value.push('\\'),
        }
    }
    value
}

fn format_value(value: &str, old: Option<&Var>) -> String {
    if let Some(old) = old
        && old.template
        && value.contains('$')
    {
        return match old.quote {
            Some(_) => format!("\"{value}\""),
            None => value.into(),
        };
    }
    let double_quoted = old.is_some_and(|old| old.quote == Some('"'));
    if double_quoted && !value.contains(['\\', '"', '$', '\n']) {
        format!("\"{value}\"")
    } else if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || r"_-./:\@%+,=".contains(c))
    {
        value.into()
    } else if !value.contains(['\'', '\\']) {
        format!("'{value}'")
    } else {
        let escaped = value
            .replace('\\', r"\\")
            .replace('"', "\\\"")
            .replace('$', r"\$")
            .replace('\n', r"\n");
        format!("\"{escaped}\"")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# database\nDB_USER=admin # the owner\nexport DB_PASS='old pass'\n\n\
        URL=\"http://${HOST}/\"\nEMPTY=\nCERT=\"line one\nline two\"\n  LAST = 1";

    fn value(text: &str, key: &str) -> String {
        parse(text)
            .unwrap()
            .into_iter()
            .find(|var| var.key == key)
            .unwrap()
            .value
    }

    #[test]
    fn reads_values() {
        let keys: Vec<_> = parse(FILE)
            .unwrap()
            .into_iter()
            .map(|var| var.key)
            .collect();
        assert_eq!(keys, ["DB_USER", "DB_PASS", "URL", "EMPTY", "CERT", "LAST"]);
        assert_eq!(value(FILE, "DB_USER"), "admin");
        assert_eq!(value(FILE, "DB_PASS"), "old pass");
        assert_eq!(value(FILE, "URL"), "http://${HOST}/");
        assert_eq!(value(FILE, "EMPTY"), "");
        assert_eq!(value(FILE, "CERT"), "line one\nline two");
        assert_eq!(value(FILE, "LAST"), "1");
    }

    #[test]
    fn changes_only_the_value() {
        for (key, new, from, to) in [
            ("DB_USER", "root", "=admin #", "=root #"),
            ("DB_PASS", "a$b #c", "'old pass'", "'a$b #c'"),
            (
                "URL",
                "https://${HOST}/",
                "\"http://${HOST}/\"",
                "\"https://${HOST}/\"",
            ),
            ("EMPTY", "x", "EMPTY=\n", "EMPTY=x\n"),
            ("LAST", "2", "LAST = 1", "LAST = 2"),
        ] {
            assert_eq!(set(FILE, key, new).unwrap(), FILE.replacen(from, to, 1));
        }
        assert_eq!(set(FILE, "DB_USER", "admin").unwrap(), FILE);
        assert_eq!(set(FILE, "NEW", "1").unwrap(), format!("{FILE}\nNEW=1\n"));
    }

    #[test]
    fn keeps_windows_line_endings() {
        let text = "A=1\r\n# note\r\nB=2\r\n";
        assert_eq!(set(text, "A", "3").unwrap(), "A=3\r\n# note\r\nB=2\r\n");
        assert_eq!(set(text, "C", "3").unwrap(), format!("{text}C=3\r\n"));
    }

    #[test]
    fn last_duplicate_wins() {
        assert_eq!(set("A=1\nA=2\n", "A", "3").unwrap(), "A=1\nA=3\n");
    }

    #[test]
    fn odd_values_survive() {
        for new in [
            r"C:\data\",
            "it's",
            r#"a"b'c\d$e"#,
            "$$",
            " spaces ",
            "a #b",
            "#a",
            "grün",
            "a\nb",
            r"\'",
        ] {
            for text in ["A=1\n", "A='1'\n", "A=\"1\"\n", "B=1\n"] {
                assert_eq!(value(&set(text, "A", new).unwrap(), "A"), new, "{text}");
            }
        }
    }

    #[test]
    fn errors_hide_the_content() {
        for text in ["A=1\nmy secret\n", "A=1\nB='secret\n", "A=1\nse cret=1\n"] {
            let error = parse(text).unwrap_err();
            assert!(
                error.contains("line 2") && !error.contains("cret"),
                "{error}"
            );
        }
        assert!(set("", "BAD KEY", "1").is_err());
    }
}
