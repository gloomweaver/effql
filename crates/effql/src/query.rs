//! Parsing `-- name: X :mode` blocks out of `.sql` files.
//!
//! Parameters are found with a small lexer that understands Postgres string
//! literals, quoted identifiers, dollar-quoted strings and comments, so an `@`
//! inside `'a@b.com'` or a comment is never mistaken for a parameter.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::ResolvedConfig;
use crate::types::{NullabilityOverride, ParsedParameter, ParsedQuery, QueryMode};

pub fn load_queries(config: &ResolvedConfig) -> Result<Vec<ParsedQuery>> {
    let mut queries = Vec::new();
    for file in query_files(config)? {
        let contents = std::fs::read_to_string(&file)
            .with_context(|| format!("Could not read {}", file.display()))?;
        queries.extend(parse_sql_file(&file, &contents)?);
    }
    check_unique_names(&queries)?;
    Ok(queries)
}

/// The `.sql` files the `queries` globs match, sorted.
pub fn query_files(config: &ResolvedConfig) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();

    for pattern in &config.query_patterns {
        let absolute = config.root_dir.join(pattern.trim_start_matches("./"));
        let pattern_str = absolute.to_string_lossy();
        let entries = glob::glob(&pattern_str)
            .with_context(|| format!("Invalid query glob \"{pattern}\""))?;
        for entry in entries {
            let path = entry?;
            if path.is_file() {
                files.push(path);
            }
        }
    }

    files.sort();
    files.dedup();
    Ok(files)
}

fn check_unique_names(queries: &[ParsedQuery]) -> Result<()> {
    let mut seen: HashMap<&str, &ParsedQuery> = HashMap::new();
    for query in queries {
        if let Some(first) = seen.insert(&query.name, query) {
            bail!(
                "Query name {} is defined twice: {} and {}",
                query.name,
                first.location(),
                query.location()
            );
        }
    }
    Ok(())
}

struct Header {
    name: String,
    mode: QueryMode,
    /// 1-based line number.
    line: usize,
    /// Byte offset where the query body starts (after the header line).
    body_start: usize,
    /// Byte offset where the header line starts.
    start: usize,
}

fn parse_header(line: &str) -> Option<(String, &str)> {
    let rest = line.trim_end().strip_prefix("--")?.trim_start();
    let rest = rest.strip_prefix("name:")?.trim_start();
    let (name, rest) = rest.split_once(char::is_whitespace)?;
    let mode = rest.trim().strip_prefix(':')?;
    let mut chars = name.chars();
    let valid_name = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid_name || mode.is_empty() || mode.contains(char::is_whitespace) {
        return None;
    }
    Some((name.to_owned(), mode))
}

pub fn parse_sql_file(source_file: &Path, contents: &str) -> Result<Vec<ParsedQuery>> {
    let mut headers = Vec::new();
    let mut offset = 0;

    for (index, line) in contents.split_inclusive('\n').enumerate() {
        if let Some((name, mode)) = parse_header(line) {
            let Some(mode) = QueryMode::parse(mode) else {
                bail!(
                    "{}:{}: unknown query mode :{mode} for {name} (expected :one, :maybeOne, :many, :nonEmpty, :exec or :execrows)",
                    source_file.display(),
                    index + 1
                );
            };
            headers.push(Header {
                name,
                mode,
                line: index + 1,
                body_start: offset + line.len(),
                start: offset,
            });
        }
        offset += line.len();
    }

    headers
        .iter()
        .enumerate()
        .map(|(index, header)| {
            let end = headers
                .get(index + 1)
                .map_or(contents.len(), |next| next.start);
            parse_query(source_file, header, &contents[header.body_start..end])
        })
        .collect()
}

fn parse_query(source_file: &Path, header: &Header, body: &str) -> Result<ParsedQuery> {
    let location = format!("{}:{}", source_file.display(), header.line);
    let lexed =
        lex(body).map_err(|message| anyhow::anyhow!("{location}: {}: {message}", header.name))?;

    if lexed.sql.trim().is_empty() {
        bail!("{location}: query {} does not contain SQL", header.name);
    }

    Ok(ParsedQuery {
        name: header.name.clone(),
        mode: header.mode,
        source_file: PathBuf::from(source_file),
        line: header.line,
        sql: lexed.sql.trim().to_owned(),
        normalized_sql: lexed.normalized.trim().to_owned(),
        params: lexed.params,
        nullability: lexed.nullability,
    })
}

struct Lexed {
    sql: String,
    normalized: String,
    params: Vec<ParsedParameter>,
    nullability: Vec<NullabilityOverride>,
}

#[derive(Clone, Copy)]
enum State {
    Normal,
    SingleQuote { backslash_escapes: bool },
    DoubleQuote { start: usize },
    LineComment,
    BlockComment { depth: usize },
}

const OPERATOR_CHARS: &[u8] = b"+-*/<>=~!@#%^&|`?";

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Turns a trailing `IN (` / `NOT IN (` into `= ANY(` / `<> ALL(`.
fn rewrite_in_list(sql: &mut String) -> bool {
    let trimmed = sql.trim_end();
    let Some(before_paren) = trimmed.strip_suffix('(') else {
        return false;
    };
    let before_paren = before_paren.trim_end();
    let len = before_paren.len();
    if len < 2 || !before_paren[len - 2..].eq_ignore_ascii_case("in") {
        return false;
    }
    let before_in = &before_paren[..len - 2];
    if before_in.bytes().last().is_some_and(is_ident_char) {
        return false;
    }
    let before_in = before_in.trim_end();
    let (cut, replacement) = if before_in.len() >= 3
        && before_in[before_in.len() - 3..].eq_ignore_ascii_case("not")
        && !before_in[..before_in.len() - 3]
            .bytes()
            .last()
            .is_some_and(is_ident_char)
    {
        (before_in.len() - 3, "<> ALL(")
    } else {
        (len - 2, "= ANY(")
    };
    sql.truncate(cut);
    sql.push_str(replacement);
    true
}

/// Scans one query body. Returns the SQL up to its terminating `;`, the same
/// SQL with `@name` replaced by `$n`, and the parameters in first-seen order.
fn lex(body: &str) -> std::result::Result<Lexed, String> {
    let bytes = body.as_bytes();
    let mut state = State::Normal;
    let mut normalized = String::with_capacity(body.len());
    let mut params: Vec<ParsedParameter> = Vec::new();
    let mut nullability: Vec<NullabilityOverride> = Vec::new();
    let mut copied = 0; // bytes of `body` already appended to `normalized`
    let mut end: Option<usize> = None; // offset of the terminating `;`
    let mut i = 0;

    while i < bytes.len() {
        let c = bytes[i];
        match state {
            State::Normal => {
                if end.is_some() {
                    // After the terminating `;` only whitespace and comments may follow.
                    if c == b'-' && bytes.get(i + 1) == Some(&b'-') {
                        state = State::LineComment;
                        i += 2;
                        continue;
                    }
                    if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        state = State::BlockComment { depth: 1 };
                        i += 2;
                        continue;
                    }
                    if c == b';' || c.is_ascii_whitespace() {
                        i += 1;
                        continue;
                    }
                    return Err(
                        "contains more than one statement; put each statement under its own `-- name:` header"
                            .to_owned(),
                    );
                }

                match c {
                    b'\'' => {
                        let backslash_escapes = i > 0
                            && matches!(bytes[i - 1], b'e' | b'E')
                            && (i < 2 || !is_ident_char(bytes[i - 2]));
                        state = State::SingleQuote { backslash_escapes };
                        i += 1;
                    }
                    b'"' => {
                        state = State::DoubleQuote { start: i };
                        i += 1;
                    }
                    b'-' if bytes.get(i + 1) == Some(&b'-') => {
                        state = State::LineComment;
                        i += 2;
                    }
                    b'/' if bytes.get(i + 1) == Some(&b'*') => {
                        state = State::BlockComment { depth: 1 };
                        i += 2;
                    }
                    b'$' => {
                        // Dollar quote: $tag$ ... $tag$ where tag is empty or an identifier.
                        if let Some(tag_len) = dollar_tag(&bytes[i..]) {
                            let tag = &body[i..i + tag_len];
                            match body[i + tag_len..].find(tag) {
                                Some(close) => i += tag_len + close + tag_len,
                                None => return Err("unterminated dollar-quoted string".to_owned()),
                            }
                        } else {
                            i += 1;
                        }
                    }
                    b';' => {
                        end = Some(i);
                        i += 1;
                    }
                    b'@' => {
                        let prev_is_operator_or_ident = i > 0
                            && (OPERATOR_CHARS.contains(&bytes[i - 1])
                                || is_ident_char(bytes[i - 1]));
                        let next_starts_ident =
                            bytes.get(i + 1).is_some_and(|&n| is_ident_start(n));

                        if !prev_is_operator_or_ident && next_starts_ident {
                            let mut j = i + 1;
                            while j < bytes.len() && is_ident_char(bytes[j]) {
                                j += 1;
                            }
                            let name = &body[i + 1..j];
                            // `@name?`: nullable. Not before an operator or a
                            // quote, so jsonb `@doc?|'{a}'` stays an operator.
                            let nullable = bytes.get(j) == Some(&b'?')
                                && !bytes
                                    .get(j + 1)
                                    .is_some_and(|&n| OPERATOR_CHARS.contains(&n) || n == b'\'');
                            // `IN (@ids[])`: a list, sent as one array.
                            let list = !nullable && body[j..].starts_with("[]");
                            let index = match params.iter_mut().find(|p| p.name == name) {
                                Some(p) => {
                                    p.nullable |= nullable;
                                    p.index
                                }
                                None => {
                                    let index = params.len() + 1;
                                    params.push(ParsedParameter {
                                        name: name.to_owned(),
                                        index,
                                        nullable,
                                    });
                                    index
                                }
                            };
                            normalized.push_str(&body[copied..i]);
                            let mut after = j + usize::from(nullable);
                            if list {
                                after = j + 2;
                                let close = body[after..]
                                    .find(|c: char| !c.is_ascii_whitespace())
                                    .map(|k| after + k)
                                    .filter(|&k| bytes[k] == b')');
                                match (close, rewrite_in_list(&mut normalized)) {
                                    (Some(close), true) => after = close + 1,
                                    _ => {
                                        return Err(format!(
                                            "@{name}[] must be the only item of an IN (...) list"
                                        ));
                                    }
                                }
                            }
                            normalized.push('$');
                            normalized.push_str(&index.to_string());
                            if list {
                                normalized.push(')');
                            }
                            copied = after;
                            i = after;
                        } else {
                            i += 1;
                        }
                    }
                    _ => i += 1,
                }
            }
            State::SingleQuote { backslash_escapes } => {
                if backslash_escapes && c == b'\\' {
                    i += 2;
                } else if c == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        state = State::Normal;
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            State::DoubleQuote { start } => {
                if c == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                    } else {
                        // `AS "bio?"` / `AS "id!"` override nullability; the
                        // suffix is dropped from the SQL that runs.
                        let ident = &body[start + 1..i];
                        if end.is_none()
                            && ident.len() > 1
                            && let Some(suffix @ (b'?' | b'!')) = ident.bytes().last()
                        {
                            let name = ident[..ident.len() - 1].replace("\"\"", "\"");
                            normalized.push_str(&body[copied..i - 1]);
                            copied = i;
                            nullability.push(NullabilityOverride {
                                column: name,
                                nullable: suffix == b'?',
                            });
                        }
                        state = State::Normal;
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            State::LineComment => {
                if c == b'\n' {
                    state = State::Normal;
                }
                i += 1;
            }
            State::BlockComment { depth } => {
                if c == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    state = if depth == 1 {
                        State::Normal
                    } else {
                        State::BlockComment { depth: depth - 1 }
                    };
                    i += 2;
                } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    state = State::BlockComment { depth: depth + 1 };
                    i += 2;
                } else {
                    i += 1;
                }
            }
        }
    }

    match state {
        State::SingleQuote { .. } => return Err("unterminated string literal".to_owned()),
        State::DoubleQuote { .. } => return Err("unterminated quoted identifier".to_owned()),
        State::BlockComment { .. } => return Err("unterminated block comment".to_owned()),
        State::Normal | State::LineComment => {}
    }

    let stop = end.unwrap_or(body.len());
    let sql = body[..stop].to_owned();
    if copied <= stop {
        normalized.push_str(&body[copied..stop]);
    }

    Ok(Lexed {
        sql,
        normalized,
        params,
        nullability,
    })
}

/// Length of a `$tag$` opener at the start of `bytes`, if it is one.
/// `$1` (a positional parameter) is not a dollar quote.
fn dollar_tag(bytes: &[u8]) -> Option<usize> {
    debug_assert_eq!(bytes.first(), Some(&b'$'));
    if bytes.get(1) == Some(&b'$') {
        return Some(2);
    }
    let first = *bytes.get(1)?;
    if !is_ident_start(first) {
        return None;
    }
    let mut j = 2;
    while j < bytes.len() && is_ident_char(bytes[j]) {
        j += 1;
    }
    (bytes.get(j) == Some(&b'$')).then_some(j + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(contents: &str) -> Result<Vec<ParsedQuery>> {
        parse_sql_file(Path::new("/repo/users.sql"), contents)
    }

    #[test]
    fn parses_annotations_and_named_params() {
        let queries = parse(
            "-- name: GetUser :one\nSELECT id, email\nFROM users\nWHERE id = @id::uuid;\n\n-- name: DeleteUser :exec\nDELETE FROM users\nWHERE id = @id::uuid;",
        )
        .unwrap();

        assert_eq!(queries.len(), 2);
        assert_eq!(queries[0].name, "GetUser");
        assert_eq!(queries[0].mode, QueryMode::One);
        assert_eq!(queries[0].line, 1);
        assert_eq!(
            queries[0].normalized_sql,
            "SELECT id, email\nFROM users\nWHERE id = $1::uuid"
        );
        assert_eq!(
            queries[0].sql,
            "SELECT id, email\nFROM users\nWHERE id = @id::uuid"
        );
        assert_eq!(
            queries[0].params,
            vec![ParsedParameter {
                name: "id".into(),
                index: 1,
                nullable: false
            }]
        );
        assert_eq!(queries[1].mode, QueryMode::Exec);
        assert_eq!(queries[1].line, 6);
        assert_eq!(
            queries[1].normalized_sql,
            "DELETE FROM users\nWHERE id = $1::uuid"
        );
    }

    #[test]
    fn params_do_not_need_casts_and_reuse_indexes() {
        let queries =
            parse("-- name: Q :many\nSELECT * FROM t WHERE a = @a OR b = @b OR c = @a").unwrap();
        assert_eq!(
            queries[0].normalized_sql,
            "SELECT * FROM t WHERE a = $1 OR b = $2 OR c = $1"
        );
        assert_eq!(queries[0].params.len(), 2);
    }

    #[test]
    fn ignores_at_signs_in_strings_comments_and_operators() {
        let queries = parse(
            r#"-- name: Q :many
SELECT '@nope', E'\'@nope', "col@nope", $$ @nope $$, $tag$ @nope $tag$
FROM t -- @nope
/* @nope /* nested @nope */ */
WHERE tags @> @tags AND tags <@ @tags AND email = 'a@b.com' AND x = $1;"#,
        )
        .unwrap();
        let q = &queries[0];
        assert_eq!(
            q.params,
            vec![ParsedParameter {
                name: "tags".into(),
                index: 1,
                nullable: false
            }]
        );
        assert!(q.normalized_sql.contains("tags @> $1 AND tags <@ $1"));
        assert!(q.normalized_sql.contains("'a@b.com'"));
    }

    #[test]
    fn strips_nullability_suffixes_from_aliases() {
        let queries = parse(
            "-- name: Q :many\nSELECT p.bio AS \"bio!\", u.id AS \"id?\", \"a\"\"b\" AS \"x\"\"y?\", '\"no?\"' FROM t",
        )
        .unwrap();
        let q = &queries[0];
        assert_eq!(
            q.normalized_sql,
            "SELECT p.bio AS \"bio\", u.id AS \"id\", \"a\"\"b\" AS \"x\"\"y\", '\"no?\"' FROM t"
        );
        assert!(q.sql.contains("\"bio!\""));
        assert_eq!(
            q.nullability,
            vec![
                NullabilityOverride {
                    column: "bio".into(),
                    nullable: false
                },
                NullabilityOverride {
                    column: "id".into(),
                    nullable: true
                },
                NullabilityOverride {
                    column: "x\"y".into(),
                    nullable: true
                },
            ]
        );
    }

    #[test]
    fn drops_trailing_comments_after_semicolon() {
        let queries = parse("-- name: Q :one\nSELECT 1;\n-- trailing note\n\n").unwrap();
        assert_eq!(queries[0].sql, "SELECT 1");
    }

    #[test]
    fn rejects_multiple_statements() {
        let error = parse("-- name: Q :exec\nDELETE FROM a; DELETE FROM b;").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("/repo/users.sql:1: Q: contains more than one statement")
        );
    }

    #[test]
    fn rejects_empty_and_unterminated() {
        assert!(
            parse("-- name: Q :one\n\n")
                .unwrap_err()
                .to_string()
                .contains("does not contain SQL")
        );
        assert!(
            parse("-- name: Q :one\nSELECT 'x")
                .unwrap_err()
                .to_string()
                .contains("unterminated string")
        );
    }

    #[test]
    fn rejects_unknown_mode() {
        let error = parse("-- name: Q :first\nSELECT 1").unwrap_err();
        assert!(error.to_string().contains("unknown query mode :first"));
    }

    #[test]
    fn rejects_duplicate_names() {
        let mut queries = parse("-- name: Q :one\nSELECT 1").unwrap();
        queries.extend(
            parse_sql_file(Path::new("/repo/other.sql"), "\n-- name: Q :one\nSELECT 2").unwrap(),
        );
        let error = check_unique_names(&queries).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Query name Q is defined twice: /repo/users.sql:1 and /repo/other.sql:2"
        );
    }

    #[test]
    fn reads_nullable_and_list_params() {
        let queries = parse(
            "-- name: Q :many\nSELECT * FROM t WHERE (a = @a? OR @a? IS NULL) AND b IN (@ids[]) AND c not in ( @skip[] ) AND d ?| @keys",
        )
        .unwrap();
        let query = &queries[0];
        assert_eq!(
            query.normalized_sql,
            "SELECT * FROM t WHERE (a = $1 OR $1 IS NULL) AND b = ANY($2) AND c <> ALL($3) AND d ?| $4"
        );
        let params: Vec<(&str, bool)> = query
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.nullable))
            .collect();
        assert_eq!(
            params,
            [
                ("a", true),
                ("ids", false),
                ("skip", false),
                ("keys", false)
            ]
        );

        let error = parse("-- name: Q :many\nSELECT @ids[]").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("@ids[] must be the only item of an IN (...) list")
        );
        let error = parse("-- name: Q :many\nSELECT 1 WHERE a IN (@ids[], 2)").unwrap_err();
        assert!(error.to_string().contains("only item"));
    }
}
