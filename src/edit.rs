use anyhow::{Result, anyhow};

use crate::manifest::Dependency;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ident,
    String,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Equals,
    Comma,
    Semicolon,
    Other,
}

#[derive(Clone, Copy, Debug)]
struct Token {
    kind: Kind,
    start: usize,
    end: usize,
}

#[derive(Debug)]
struct EditProblem {
    offset: usize,
    reason: String,
}

type EResult<T> = std::result::Result<T, EditProblem>;

fn problem(offset: usize, reason: impl Into<String>) -> EditProblem {
    EditProblem {
        offset,
        reason: reason.into(),
    }
}

#[derive(Debug)]
struct Field {
    key: String,
    start: usize,
    value_start_token: usize,
    value_end_token: usize,
    value_end: usize,
    sep_token: Option<usize>,
}

struct TextEdit {
    start: usize,
    end: usize,
    replacement: String,
}

pub fn add_dependency(source: &str, dep: &Dependency) -> Result<String> {
    let tokens = lex(source);
    let (top_open, top_close) =
        find_return_table(source, &tokens).map_err(|err| manual_error(source, &err))?;
    let top_fields = parse_table_fields(source, &tokens, top_open, top_close)
        .map_err(|err| manual_error(source, &err))?;

    let entry = format_dependency(dep);

    if let Some(deps_field) = top_fields.iter().find(|field| field.key == "deps") {
        let (deps_open, deps_close) =
            deps_table_span(&tokens, deps_field).map_err(|err| manual_error(source, &err))?;
        let deps_fields = parse_table_fields(source, &tokens, deps_open, deps_close)
            .map_err(|err| manual_error(source, &err))?;
        let edits = insert_dependency_edits(
            source,
            &tokens,
            deps_open,
            deps_close,
            &deps_fields,
            deps_field.start,
            &entry,
        )
        .map_err(|err| manual_error(source, &err))?;
        return Ok(apply_edits(source, edits));
    }

    // There is no deps field yet: append one to the returned top-level table.
    let (field_indent, _) = top_field_indent(source, &top_fields, top_open);
    let deps_entry_indent = format!("{field_indent}  ");
    let deps_field_block =
        format!("{field_indent}deps = {{\n{deps_entry_indent}{entry}\n{field_indent}}},");
    let edits = insert_field_block(
        source,
        &tokens,
        top_open,
        top_close,
        &top_fields,
        &deps_field_block,
        &field_indent,
    )
    .map_err(|err| manual_error(source, &err))?;
    Ok(apply_edits(source, edits))
}

pub fn remove_dependency(source: &str, name: &str) -> Result<String> {
    let tokens = lex(source);
    let (top_open, top_close) =
        find_return_table(source, &tokens).map_err(|err| manual_error(source, &err))?;
    let top_fields = parse_table_fields(source, &tokens, top_open, top_close)
        .map_err(|err| manual_error(source, &err))?;
    let deps_field = top_fields
        .iter()
        .find(|field| field.key == "deps")
        .ok_or_else(|| anyhow!("dependency `{name}` is not declared in package.lua"))?;
    let (deps_open, deps_close) =
        deps_table_span(&tokens, deps_field).map_err(|err| manual_error(source, &err))?;
    let deps_fields = parse_table_fields(source, &tokens, deps_open, deps_close)
        .map_err(|err| manual_error(source, &err))?;
    let entry = deps_fields
        .iter()
        .find(|field| field.key == name)
        .ok_or_else(|| anyhow!("dependency `{name}` is not declared in package.lua"))?;

    let mut entry_end = entry.value_end;
    if let Some(sep) = entry.sep_token {
        entry_end = tokens[sep].end;
    }
    let entry_start = entry.start;
    let line_start = line_start(source, entry_start);
    let prefix = &source[line_start..entry_start];
    let remove_start;
    let remove_end;
    if prefix.chars().all(|ch| ch == ' ' || ch == '\t') {
        let line_end = source[entry_end..]
            .find('\n')
            .map(|index| entry_end + index)
            .unwrap_or(source.len());
        let remainder = &source[entry_end..line_end];
        remove_start = line_start;
        if remainder
            .chars()
            .all(|ch| ch == ' ' || ch == '\t' || ch == '\r')
        {
            remove_end = if line_end < source.len() {
                line_end + 1
            } else {
                line_end
            };
        } else {
            // Keep an inline comment that follows the removed entry.
            remove_end = entry_end;
        }
    } else {
        remove_start = entry_start;
        remove_end = entry_end;
    }
    Ok(apply_edits(
        source,
        vec![TextEdit {
            start: remove_start,
            end: remove_end,
            replacement: String::new(),
        }],
    ))
}

pub fn set_dependency_tag(source: &str, name: &str, new_tag: &str) -> Result<String> {
    let tokens = lex(source);
    let (top_open, top_close) =
        find_return_table(source, &tokens).map_err(|err| manual_error(source, &err))?;
    let top_fields = parse_table_fields(source, &tokens, top_open, top_close)
        .map_err(|err| manual_error(source, &err))?;
    let deps_field = top_fields
        .iter()
        .find(|field| field.key == "deps")
        .ok_or_else(|| anyhow!("dependency `{name}` is not declared in package.lua"))?;
    let (deps_open, deps_close) =
        deps_table_span(&tokens, deps_field).map_err(|err| manual_error(source, &err))?;
    let deps_fields = parse_table_fields(source, &tokens, deps_open, deps_close)
        .map_err(|err| manual_error(source, &err))?;
    let entry = deps_fields
        .iter()
        .find(|field| field.key == name)
        .ok_or_else(|| anyhow!("dependency `{name}` is not declared in package.lua"))?;
    if tokens[entry.value_start_token].kind != Kind::LBrace {
        return Err(manual_error(
            source,
            &problem(
                entry.start,
                format!("dependency `{name}` is not a literal table"),
            ),
        ));
    }
    let entry_close = matching_brace(&tokens, entry.value_start_token)
        .map_err(|err| manual_error(source, &err))?;
    if entry_close != entry.value_end_token {
        return Err(manual_error(
            source,
            &problem(
                entry.start,
                format!("dependency `{name}` is not a literal table"),
            ),
        ));
    }
    let entry_fields = parse_table_fields(source, &tokens, entry.value_start_token, entry_close)
        .map_err(|err| manual_error(source, &err))?;
    let tag_field = entry_fields
        .iter()
        .find(|field| field.key == "tag")
        .ok_or_else(|| anyhow!("dependency `{name}` does not set a tag in package.lua"))?;
    if tag_field.value_start_token != tag_field.value_end_token
        || tokens[tag_field.value_start_token].kind != Kind::String
    {
        return Err(manual_error(
            source,
            &problem(
                tag_field.start,
                format!("tag for dependency `{name}` is not a literal string"),
            ),
        ));
    }
    let tag_token = tokens[tag_field.value_start_token];
    let raw = &source[tag_token.start..tag_token.end];
    Ok(apply_edits(
        source,
        vec![TextEdit {
            start: tag_token.start,
            end: tag_token.end,
            replacement: replace_lua_string(raw, new_tag),
        }],
    ))
}

fn insert_dependency_edits(
    source: &str,
    tokens: &[Token],
    open: usize,
    close: usize,
    fields: &[Field],
    deps_field_start: usize,
    entry: &str,
) -> EResult<Vec<TextEdit>> {
    let close_pos = tokens[close].start;
    let open_end = tokens[open].end;
    let deps_indent = line_indent(source, deps_field_start).unwrap_or_default();
    let entry_indent = fields
        .last()
        .and_then(|field| line_indent(source, field.start))
        .filter(|indent| !indent.is_empty())
        .unwrap_or_else(|| format!("{deps_indent}  "));
    let mut edits = Vec::new();

    if line_indent(source, close_pos).is_some() && source[open_end..close_pos].contains('\n') {
        if let Some(last) = fields.last()
            && last.sep_token.is_none()
        {
            edits.push(TextEdit {
                start: last.value_end,
                end: last.value_end,
                replacement: ",".to_string(),
            });
        }
        let close_line = line_start(source, close_pos);
        edits.push(TextEdit {
            start: close_line,
            end: close_line,
            replacement: format!("{entry_indent}{entry},\n"),
        });
        return Ok(edits);
    }

    if fields.is_empty() && source[open_end..close_pos].trim().is_empty() {
        let close_indent = deps_indent;
        edits.push(TextEdit {
            start: open_end,
            end: close_pos,
            replacement: format!("\n{entry_indent}{entry},\n{close_indent}"),
        });
        return Ok(edits);
    }

    if let Some(last) = fields.last()
        && last.sep_token.is_none()
    {
        edits.push(TextEdit {
            start: last.value_end,
            end: last.value_end,
            replacement: ",".to_string(),
        });
    }
    let needs_space = !source[..close_pos]
        .chars()
        .next_back()
        .is_some_and(char::is_whitespace);
    let replacement = if needs_space {
        format!(" {entry},")
    } else {
        format!("{entry}, ")
    };
    edits.push(TextEdit {
        start: close_pos,
        end: close_pos,
        replacement,
    });
    Ok(edits)
}

fn insert_field_block(
    source: &str,
    tokens: &[Token],
    open: usize,
    close: usize,
    fields: &[Field],
    block: &str,
    field_indent: &str,
) -> EResult<Vec<TextEdit>> {
    let close_pos = tokens[close].start;
    let open_end = tokens[open].end;
    let mut edits = Vec::new();
    if let Some(last) = fields.last()
        && last.sep_token.is_none()
    {
        edits.push(TextEdit {
            start: last.value_end,
            end: last.value_end,
            replacement: ",".to_string(),
        });
    }
    if line_indent(source, close_pos).is_some() && source[open_end..close_pos].contains('\n') {
        let close_line = line_start(source, close_pos);
        edits.push(TextEdit {
            start: close_line,
            end: close_line,
            replacement: format!("{block}\n"),
        });
    } else {
        let needs_space = !source[..close_pos]
            .chars()
            .next_back()
            .is_some_and(char::is_whitespace);
        let prefix = if needs_space { " " } else { "" };
        let inline_block = if fields.is_empty() {
            let inner = block.trim_end_matches(',');
            let inner = inner.trim_start_matches(field_indent);
            format!("{prefix}{inner} ")
        } else {
            let trimmed = block.trim_start_matches(field_indent);
            format!("{prefix}{trimmed}")
        };
        edits.push(TextEdit {
            start: close_pos,
            end: close_pos,
            replacement: inline_block,
        });
    }
    Ok(edits)
}

fn top_field_indent(source: &str, fields: &[Field], open: usize) -> (String, usize) {
    for field in fields {
        if let Some(indent) = line_indent(source, field.start)
            && !indent.is_empty()
        {
            return (indent, field.start);
        }
    }
    let open_indent = line_indent(source, open).unwrap_or_default();
    (format!("{open_indent}  "), open)
}

fn format_dependency(dep: &Dependency) -> String {
    let mut fields = vec![format!("github = {}", lua_string(&dep.github))];
    if let Some(tag) = &dep.tag {
        fields.push(format!("tag = {}", lua_string(tag)));
    }
    if let Some(commit) = &dep.commit {
        fields.push(format!("commit = {}", lua_string(commit)));
    }
    fields.push(format!("target = {}", lua_string(&dep.target)));
    format!("{} = {{ {} }}", lua_key(&dep.name), fields.join(", "))
}

fn lua_key(name: &str) -> String {
    let valid_ident = name
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    if valid_ident {
        name.to_string()
    } else {
        format!("[{}]", lua_string(name))
    }
}

fn lua_string(value: &str) -> String {
    lua_quoted_string(value, '"')
}

fn lua_quoted_string(value: &str, quote: char) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if ch == quote => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push(quote);
    out
}

fn replace_lua_string(raw: &str, value: &str) -> String {
    if raw.starts_with('[') {
        let bytes = raw.as_bytes();
        let mut open_bracket = 1usize;
        while open_bracket < bytes.len() && bytes[open_bracket] == b'=' {
            open_bracket += 1;
        }
        let suffix_len = (open_bracket - 1) + 2;
        if open_bracket < bytes.len()
            && bytes[open_bracket] == b'['
            && raw.len() >= suffix_len
            && let Some(prefix) = raw.get(..open_bracket + 1)
            && let Some(suffix) = raw.get(raw.len() - suffix_len..)
        {
            return format!("{prefix}{value}{suffix}");
        }
        return lua_string(value);
    }
    match raw.chars().next() {
        Some('\'') => lua_quoted_string(value, '\''),
        _ => lua_string(value),
    }
}

fn deps_table_span(tokens: &[Token], field: &Field) -> EResult<(usize, usize)> {
    let open = field.value_start_token;
    if tokens
        .get(open)
        .is_none_or(|token| token.kind != Kind::LBrace)
    {
        return Err(problem(field.start, "`deps` is not a literal table"));
    }
    let close = matching_brace(tokens, open)?;
    if close != field.value_end_token {
        return Err(problem(field.start, "`deps` is not a literal table"));
    }
    Ok((open, close))
}

fn parse_table_fields(
    source: &str,
    tokens: &[Token],
    open: usize,
    close: usize,
) -> EResult<Vec<Field>> {
    let mut fields = Vec::new();
    let mut i = open + 1;
    while i < close {
        if matches!(tokens[i].kind, Kind::Comma | Kind::Semicolon) {
            return Err(problem(tokens[i].start, "unexpected table separator"));
        }
        let key_start = i;
        let (key, mut next) = parse_key(source, tokens, i, close)?;
        if next >= close || tokens[next].kind != Kind::Equals {
            return Err(problem(
                tokens[key_start].start,
                "table entry is not a `key = value` field",
            ));
        }
        next += 1;
        if next >= close {
            return Err(problem(tokens[key_start].start, "field is missing a value"));
        }
        let value_start = next;
        let mut depth = 0i32;
        let mut j = value_start;
        let mut sep_token = None;
        while j < close {
            match tokens[j].kind {
                Kind::LBrace | Kind::LBracket | Kind::LParen => depth += 1,
                Kind::RBrace | Kind::RBracket | Kind::RParen => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                Kind::Comma | Kind::Semicolon if depth == 0 => {
                    sep_token = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        let value_end_token = match sep_token {
            Some(sep) => sep.checked_sub(1),
            None => Some(close - 1),
        }
        .filter(|&end| end >= value_start)
        .ok_or_else(|| problem(tokens[key_start].start, "field is missing a value"))?;
        fields.push(Field {
            key,
            start: tokens[key_start].start,
            value_start_token: value_start,
            value_end_token,
            value_end: tokens[value_end_token].end,
            sep_token,
        });
        i = match sep_token {
            Some(sep) => sep + 1,
            None => close,
        };
    }
    Ok(fields)
}

fn parse_key(
    source: &str,
    tokens: &[Token],
    index: usize,
    close: usize,
) -> EResult<(String, usize)> {
    let token = tokens[index];
    match token.kind {
        Kind::Ident => Ok((source[token.start..token.end].to_string(), index + 1)),
        Kind::LBracket => {
            let Some(string_token) = tokens.get(index + 1) else {
                return Err(problem(token.start, "unterminated table key"));
            };
            if string_token.kind != Kind::String || index + 2 >= close {
                return Err(problem(token.start, "unsupported table key syntax"));
            }
            if tokens[index + 2].kind != Kind::RBracket {
                return Err(problem(token.start, "unterminated table key"));
            }
            let key = decode_string(source, *string_token)
                .ok_or_else(|| problem(token.start, "unsupported string key syntax"))?;
            Ok((key, index + 3))
        }
        _ => Err(problem(token.start, "unsupported table key syntax")),
    }
}

fn decode_string(source: &str, token: Token) -> Option<String> {
    let raw = &source[token.start..token.end];
    if raw.starts_with('[') {
        // Long bracket string: [[text]] or [=[text]=].
        let bytes = raw.as_bytes();
        let mut open_bracket = 1usize;
        while open_bracket < bytes.len() && bytes[open_bracket] == b'=' {
            open_bracket += 1;
        }
        if open_bracket >= bytes.len() || bytes[open_bracket] != b'[' {
            return None;
        }
        let eq_count = open_bracket - 1;
        let suffix_len = eq_count + 2;
        let end = raw.len().checked_sub(suffix_len)?;
        if end < open_bracket + 1 {
            return None;
        }
        return Some(raw[open_bracket + 1..end].to_string());
    }
    let quote = raw.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    if !raw.ends_with(quote) || raw.len() < 2 {
        return None;
    }
    let inner = &raw[1..raw.len() - 1];
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            '\'' => out.push('\''),
            other => out.push(other),
        }
    }
    Some(out)
}

fn find_return_table(source: &str, tokens: &[Token]) -> EResult<(usize, usize)> {
    for i in 0..tokens.len() {
        if tokens[i].kind != Kind::Ident || &source[tokens[i].start..tokens[i].end] != "return" {
            continue;
        }
        if i + 1 >= tokens.len() || tokens[i + 1].kind != Kind::LBrace {
            continue;
        }
        let close = matching_brace(tokens, i + 1)?;
        let trailing_ok = close + 1 == tokens.len()
            || (close + 2 == tokens.len() && tokens[close + 1].kind == Kind::Semicolon);
        if trailing_ok {
            return Ok((i + 1, close));
        }
    }
    Err(problem(
        0,
        "package.lua does not end with a returned table literal",
    ))
}

fn matching_brace(tokens: &[Token], open: usize) -> EResult<usize> {
    let mut depth = 0i32;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.kind {
            Kind::LBrace => depth += 1,
            Kind::RBrace => {
                depth -= 1;
                if depth == 0 {
                    return Ok(index);
                }
            }
            _ => {}
        }
    }
    Err(problem(tokens[open].start, "unbalanced braces in table"))
}

fn lex(source: &str) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if byte == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            let after = i + 2;
            if let Some(end) = long_bracket_end(bytes, after) {
                i = end;
            } else {
                let mut j = after;
                while j < bytes.len() && bytes[j] != b'\n' {
                    j += 1;
                }
                i = j;
            }
            continue;
        }
        if byte == b'[' {
            if let Some(end) = long_bracket_end(bytes, i) {
                tokens.push(Token {
                    kind: Kind::String,
                    start: i,
                    end,
                });
                i = end;
                continue;
            }
            tokens.push(Token {
                kind: Kind::LBracket,
                start: i,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            let quote = byte;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            tokens.push(Token {
                kind: Kind::String,
                start,
                end: i,
            });
            continue;
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Token {
                kind: Kind::Ident,
                start,
                end: i,
            });
            continue;
        }
        let kind = match byte {
            b'{' => Kind::LBrace,
            b'}' => Kind::RBrace,
            b'(' => Kind::LParen,
            b')' => Kind::RParen,
            b'=' => Kind::Equals,
            b',' => Kind::Comma,
            b';' => Kind::Semicolon,
            _ => Kind::Other,
        };
        if kind == Kind::Other {
            let ch = source[i..]
                .chars()
                .next()
                .expect("valid character boundary");
            i += ch.len_utf8();
            tokens.push(Token {
                kind,
                start: i - ch.len_utf8(),
                end: i,
            });
        } else {
            tokens.push(Token {
                kind,
                start: i,
                end: i + 1,
            });
            i += 1;
        }
    }
    tokens
}

fn long_bracket_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }
    let mut i = start + 1;
    let mut equals = 0usize;
    while i < bytes.len() && bytes[i] == b'=' {
        equals += 1;
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'[' {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b']' {
            let mut j = i + 1;
            let mut seen = 0usize;
            while j < bytes.len() && bytes[j] == b'=' && seen < equals {
                seen += 1;
                j += 1;
            }
            if seen == equals && j < bytes.len() && bytes[j] == b']' {
                return Some(j + 1);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

fn line_start(source: &str, offset: usize) -> usize {
    source[..offset]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0)
}

fn line_indent(source: &str, offset: usize) -> Option<String> {
    let start = line_start(source, offset);
    let prefix = &source[start..offset];
    if prefix.chars().all(|ch| ch == ' ' || ch == '\t') {
        Some(prefix.to_string())
    } else {
        None
    }
}

fn apply_edits(source: &str, mut edits: Vec<TextEdit>) -> String {
    edits.sort_by(|left, right| {
        right
            .start
            .cmp(&left.start)
            .then_with(|| right.end.cmp(&left.end))
    });
    let mut out = source.to_string();
    for edit in edits {
        out.replace_range(edit.start..edit.end, &edit.replacement);
    }
    out
}

fn manual_error(source: &str, problem: &EditProblem) -> anyhow::Error {
    let offset = problem.offset.min(source.len());
    let line_no = source[..offset]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count()
        + 1;
    let start = line_start(source, offset);
    let end = source[offset..]
        .find('\n')
        .map(|index| offset + index)
        .unwrap_or(source.len());
    let line = source[start..end].trim_end_matches('\r');
    anyhow!(
        "cannot automatically edit package.lua ({}); edit line {line_no} by hand: {line}",
        problem.reason
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dep(name: &str, tag: &str) -> Dependency {
        Dependency {
            name: name.to_string(),
            github: format!("acme/{name}"),
            tag: Some(tag.to_string()),
            commit: None,
            target: name.to_string(),
        }
    }

    #[test]
    fn add_without_deps_field_preserves_comments() {
        let source = "-- header\nreturn {\n  name = \"app\", -- keep\n  version = \"0.1.0\",\n}\n";
        let out = add_dependency(source, &dep("alpha", "v1")).unwrap();
        assert!(out.contains("-- header\nreturn {"), "{out}");
        assert!(out.contains("name = \"app\", -- keep"), "{out}");
        assert!(
            out.contains("alpha = { github = \"acme/alpha\", tag = \"v1\", target = \"alpha\" }"),
            "{out}"
        );
    }

    #[test]
    fn add_and_remove_in_inline_deps_table() {
        let source = "return { name = \"app\", version = \"0.1.0\", deps = {} }\n";
        let added = add_dependency(source, &dep("alpha", "v1")).unwrap();
        assert!(
            added
                .contains("alpha = { github = \"acme/alpha\", tag = \"v1\", target = \"alpha\" },"),
            "{added}"
        );
        let removed = remove_dependency(&added, "alpha").unwrap();
        assert!(removed.contains("deps = {"), "{removed}");
        assert!(!removed.contains("acme/alpha"), "{removed}");
    }

    #[test]
    fn set_tag_preserves_quotes_and_comments() {
        let source = "return {\n  name = \"app\",\n  version = \"0.1.0\",\n  deps = {\n    -- keep\n    alpha = { github = \"acme/alpha\", tag = 'v1.0.0', target = \"alpha\" },\n  },\n}\n";
        let out = set_dependency_tag(source, "alpha", "v1.1.0").unwrap();
        assert!(out.contains("-- keep"), "{out}");
        assert!(out.contains("tag = 'v1.1.0'"), "{out}");
    }
}
