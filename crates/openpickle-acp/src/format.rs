//! Text cleanup and phone normalization helpers for Pickle messages.

/// Unwraps Pickle's `<bubble>...</bubble>` markup, converts `<br>` tags to newlines, unescapes
/// common HTML entities, strips Private Use Area glyphs (`\u{E000}`–`\u{F8FF}`), and collapses
/// excessive blank lines.
pub fn clean_pickle_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }

    let unwrapped = unwrap_bubbles(raw);
    let with_breaks = replace_br_tags(&unwrapped);
    let unescaped = unescape_html(&with_breaks);
    let no_pua: String = unescaped
        .chars()
        .filter(|&c| !('\u{E000}'..='\u{F8FF}').contains(&c))
        .collect();

    collapse_blank_lines(&no_pua).trim().to_owned()
}

fn unwrap_bubbles(raw: &str) -> String {
    if !raw.contains("<bubble>") && !raw.contains("</bubble>") {
        return raw.to_owned();
    }
    let mut parts = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find("<bubble>") {
        let before = rest[..start].replace("</bubble>", "");
        let before_trimmed = before.trim();
        if !before_trimmed.is_empty() {
            parts.push(before_trimmed.to_owned());
        }
        let after_open = &rest[start + "<bubble>".len()..];
        if let Some(end) = after_open.find("</bubble>") {
            let inner = after_open[..end].trim();
            if !inner.is_empty() {
                parts.push(inner.to_owned());
            }
            rest = &after_open[end + "</bubble>".len()..];
        } else {
            // Keep trailing unclosed bubble while AssistantPartial is still streaming.
            let partial = after_open.trim();
            if !partial.is_empty() {
                parts.push(partial.to_owned());
            }
            rest = "";
            break;
        }
    }
    let tail = rest.replace("</bubble>", "");
    let tail_trimmed = tail.trim();
    if !tail_trimmed.is_empty() {
        parts.push(tail_trimmed.to_owned());
    }
    parts.join("\n\n")
}

/// Structured result of parsing a T3 Code / ACP prompt envelope and delegation headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPrompt {
    /// Clean user prompt body to forward to Pickle (or match as a slash command).
    pub text: String,
    /// Delegation origin extracted from a leading `[T3 Code: ...]` header (e.g. thread ID).
    pub delegated_from: Option<String>,
    /// Sub-agent role extracted from a leading `Act as the <role> sub-agent ...` header.
    pub subagent_role: Option<String>,
}

const ENVELOPE_TAGS: &[&str] = &[
    "t3_code_instructions",
    "runtime_info",
    "pull_request_linking",
    "t3_context",
];

fn keep_t3_delegation_header_from_env() -> bool {
    std::env::var("PICKLE_KEEP_T3_DELEGATION_HEADER")
        .ok()
        .is_some_and(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
}

/// Parses a T3 Code prompt envelope using leading-anchor matching so literal mentions of
/// `<runtime_info>` or `<t3_code_instructions>` inside ordinary user text are never stripped.
///
/// Leading `[T3 Code: ...]` and `Act as ... sub-agent ...` delegation headers are extracted into
/// [`ParsedPrompt::delegated_from`] and [`ParsedPrompt::subagent_role`], and stripped from
/// [`ParsedPrompt::text`] by default unless `PICKLE_KEEP_T3_DELEGATION_HEADER=1` is set.
pub fn parse_t3_prompt(raw: &str) -> ParsedPrompt {
    parse_t3_prompt_with_options(raw, keep_t3_delegation_header_from_env())
}

/// Deterministic variant of [`parse_t3_prompt`] with explicit delegation header retention flag.
pub fn parse_t3_prompt_with_options(raw: &str, keep_delegation_header: bool) -> ParsedPrompt {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedPrompt {
            text: String::new(),
            delegated_from: None,
            subagent_role: None,
        };
    }

    let body = unwrap_anchored_t3_envelope(trimmed);
    let (stripped_body, delegated_from, subagent_role) = peel_delegation_headers(body);

    let text = if keep_delegation_header || stripped_body.is_empty() {
        body.to_owned()
    } else {
        stripped_body.to_owned()
    };

    ParsedPrompt {
        text,
        delegated_from,
        subagent_role,
    }
}

/// Strips T3 Code's harness instruction envelope (`<t3_code_instructions>`, `<runtime_info>`,
/// `<pull_request_linking>`, `<t3_context>`, `<user_request>`) and leading delegation prefixes so
/// only the actual user message is forwarded to Pickle's chat room and Turn-1 slash commands work
/// cleanly.
pub fn unwrap_t3_prompt_envelope(raw: &str) -> String {
    parse_t3_prompt(raw).text
}

fn unwrap_anchored_t3_envelope(trimmed: &str) -> &str {
    let mut rest = trimmed;
    let mut peeled_strong_envelope = false;

    loop {
        let mut progressed = false;
        for &tag in ENVELOPE_TAGS {
            if let Some(after) = peel_leading_xml_block(rest, tag) {
                rest = after.trim_start();
                if matches!(tag, "t3_code_instructions" | "t3_context") {
                    peeled_strong_envelope = true;
                }
                progressed = true;
                break;
            }
        }
        if !progressed {
            break;
        }
    }

    let has_leading_user_request =
        starts_with_open_tag(rest, "user_request") && rest.contains("</user_request>");
    if !peeled_strong_envelope && !has_leading_user_request {
        return trimmed;
    }

    // Peel trailing harness metadata blocks that follow `</user_request>` or the prompt body.
    rest = rest.trim();
    loop {
        let mut progressed = false;
        for &tag in ENVELOPE_TAGS {
            if let Some(before) = peel_trailing_xml_block(rest, tag) {
                rest = before.trim_end();
                progressed = true;
                break;
            }
        }
        if !progressed {
            break;
        }
    }

    if let Some(inner) = unwrap_anchored_xml_block(rest, "user_request") {
        rest = inner.trim();
    }

    // Strip any leading/trailing `<t3_context>` blocks inside `<user_request>`.
    loop {
        if let Some(after) = peel_leading_xml_block(rest, "t3_context") {
            rest = after.trim_start();
            continue;
        }
        if let Some(before) = peel_trailing_xml_block(rest, "t3_context") {
            rest = before.trim_end();
            continue;
        }
        break;
    }

    let final_body = rest.trim();
    if final_body.is_empty() {
        trimmed
    } else {
        final_body
    }
}

fn starts_with_open_tag(input: &str, tag: &str) -> bool {
    let open_prefix = format!("<{tag}");
    let Some(after_prefix) = input.strip_prefix(&open_prefix) else {
        return false;
    };
    after_prefix
        .chars()
        .next()
        .is_some_and(|c| c == '>' || c.is_ascii_whitespace())
}

fn peel_leading_xml_block<'a>(input: &'a str, tag: &str) -> Option<&'a str> {
    let trimmed = input.trim_start();
    if !starts_with_open_tag(trimmed, tag) {
        return None;
    }
    let open_end = trimmed.find('>')?;
    let after_open = &trimmed[open_end + 1..];
    let close_tag = format!("</{tag}>");
    let close_rel = after_open.find(&close_tag)?;
    Some(&after_open[close_rel + close_tag.len()..])
}

fn peel_trailing_xml_block<'a>(input: &'a str, tag: &str) -> Option<&'a str> {
    let trimmed = input.trim_end();
    let close_tag = format!("</{tag}>");
    let before_close = trimmed.strip_suffix(&close_tag)?;
    let open_prefix = format!("<{tag}");

    // Search backwards for the matching opening tag that has no intervening closing tag.
    let mut search_end = before_close.len();
    while let Some(open_start) = before_close[..search_end].rfind(&open_prefix) {
        let candidate = &before_close[open_start..];
        if starts_with_open_tag(candidate, tag)
            && let Some(open_end) = candidate.find('>')
        {
            let inner = &candidate[open_end + 1..];
            if !inner.contains(&close_tag) {
                return Some(&before_close[..open_start]);
            }
        }
        search_end = open_start;
    }
    None
}

fn unwrap_anchored_xml_block<'a>(input: &'a str, tag: &str) -> Option<&'a str> {
    let trimmed = input.trim();
    if !starts_with_open_tag(trimmed, tag) {
        return None;
    }
    let close_tag = format!("</{tag}>");
    let before_close = trimmed.strip_suffix(&close_tag)?;
    let open_end = before_close.find('>')?;
    Some(&before_close[open_end + 1..])
}

fn peel_delegation_headers(input: &str) -> (&str, Option<String>, Option<String>) {
    let mut rest = input.trim_start();
    let mut delegated_from: Option<String> = None;
    let mut subagent_role: Option<String> = None;

    loop {
        let (line, after_line) = split_first_line(rest);
        let line_trimmed = line.trim();

        if delegated_from.is_none()
            && let Some(source) = parse_t3_delegation_line(line_trimmed)
        {
            delegated_from = Some(source);
            rest = after_line.trim_start();
            continue;
        }

        if subagent_role.is_none()
            && let Some(role) = parse_subagent_role_line(line_trimmed)
        {
            subagent_role = Some(role);
            rest = after_line.trim_start();
            continue;
        }

        break;
    }

    (rest.trim(), delegated_from, subagent_role)
}

fn split_first_line(input: &str) -> (&str, &str) {
    match input.find('\n') {
        Some(idx) => (&input[..idx], &input[idx + 1..]),
        None => (input, ""),
    }
}

fn parse_t3_delegation_line(line: &str) -> Option<String> {
    let inner = line.strip_prefix("[T3 Code:")?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return None;
    }
    for marker in ["T3 thread \"", "thread \""] {
        if let Some(pos) = inner.find(marker) {
            let after = &inner[pos + marker.len()..];
            if let Some(end) = after.find('"') {
                let id = after[..end].trim();
                if !id.is_empty() {
                    return Some(id.to_owned());
                }
            }
        }
    }
    Some(inner.to_owned())
}

fn parse_subagent_role_line(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    if !lower.starts_with("act as ") {
        return None;
    }
    let marker_pos = lower.find("sub-agent").or_else(|| lower.find("subagent"))?;
    let tail = lower[marker_pos..].trim_end_matches('.');
    if !matches!(
        tail,
        "sub-agent" | "subagent" | "sub-agent for this task" | "subagent for this task"
    ) {
        return None;
    }

    let role_raw = line["Act as ".len()..marker_pos].trim();
    let role_lower = role_raw.to_ascii_lowercase();
    let role = if role_lower.starts_with("the ") {
        role_raw[4..].trim()
    } else if role_lower.starts_with("an ") {
        role_raw[3..].trim()
    } else if role_lower.starts_with("a ") {
        role_raw[2..].trim()
    } else {
        role_raw
    };
    if role.is_empty() {
        Some("sub-agent".to_owned())
    } else {
        Some(role.to_owned())
    }
}

fn replace_br_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(close_rel) = input[i..].find('>')
        {
            let tag = &input[i + 1..i + close_rel];
            let trimmed = tag.trim().trim_end_matches('/').trim();
            if trimmed.eq_ignore_ascii_case("br") {
                out.push('\n');
                i += close_rel + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unescape_html(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&idx| idx <= 10) {
            let entity = &after[..semi];
            if let Some(decoded) = decode_entity(entity) {
                out.push_str(&decoded);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".into()),
        "lt" => Some("<".into()),
        "gt" => Some(">".into()),
        "quot" => Some("\"".into()),
        "apos" => Some("'".into()),
        "nbsp" => Some(" ".into()),
        _ => {
            let num = entity.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num.parse::<u32>().ok()?
            };
            char::from_u32(code).map(|c| c.to_string())
        }
    }
}

fn collapse_blank_lines(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut consecutive_newlines = 0usize;
    for ch in normalized.chars() {
        if ch == '\n' {
            consecutive_newlines += 1;
            if consecutive_newlines <= 2 {
                out.push('\n');
            }
        } else {
            consecutive_newlines = 0;
            out.push(ch);
        }
    }
    out
}

/// Turns user-typed phone numbers into E.164. A leading `0` without `+` is treated as Korean (`+82`).
pub fn normalize_phone(input: &str) -> Option<String> {
    let international = input.trim_start().starts_with('+');
    let digits: String = input.chars().filter(char::is_ascii_digit).collect();
    let number = if international {
        digits
    } else {
        format!("82{}", digits.strip_prefix('0')?)
    };
    (8..=15)
        .contains(&number.len())
        .then(|| format!("+{number}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_bubbles_entities_br_and_private_use_chars() {
        let raw = "<bubble>안녕 &amp; 반가워<br/>테스트 &#39;ok&#39;\u{F8FF}</bubble><bubble>두 번째\n\n\n줄</bubble>";
        assert_eq!(
            clean_pickle_text(raw),
            "안녕 & 반가워\n테스트 'ok'\n\n두 번째\n\n줄"
        );
    }

    #[test]
    fn keeps_trailing_unclosed_bubble_while_streaming() {
        let partial = "<bubble>첫 번째 문단</bubble><bubble>두 번째 문단 작성중";
        assert_eq!(
            clean_pickle_text(partial),
            "첫 번째 문단\n\n두 번째 문단 작성중"
        );
        let done = "<bubble>첫 번째 문단</bubble><bubble>두 번째 문단 작성중 완료</bubble>";
        assert_eq!(
            clean_pickle_text(done),
            "첫 번째 문단\n\n두 번째 문단 작성중 완료"
        );
        assert!(clean_pickle_text(done).starts_with(&clean_pickle_text(partial)));
    }

    #[test]
    fn unwraps_t3_code_prompt_envelope_preserving_user_request() {
        let wrapped = "<t3_code_instructions>\n## T3 Code\nLots of harness rules\n</t3_code_instructions>\n\n<user_request>\n안녕?\n</user_request>\n<runtime_info>harness info</runtime_info>\n\n<pull_request_linking>link PR</pull_request_linking>";
        assert_eq!(unwrap_t3_prompt_envelope(wrapped), "안녕?");

        let slash_wrapped = "<t3_code_instructions>rules</t3_code_instructions>\n<user_request>\n/status\n</user_request>\n<runtime_info>x</runtime_info>";
        assert_eq!(unwrap_t3_prompt_envelope(slash_wrapped), "/status");

        let plain = "업데이트가??";
        assert_eq!(unwrap_t3_prompt_envelope(plain), "업데이트가??");

        let with_context = "<t3_code_instructions>rules</t3_code_instructions>\n<user_request>\n이거 봐줘\n<t3_context version=\"1\"><context kind=\"image\" id=\"1\">meta</context></t3_context>\n</user_request>\n<runtime_info>x</runtime_info>";
        assert_eq!(unwrap_t3_prompt_envelope(with_context), "이거 봐줘");
    }

    #[test]
    fn strips_t3_delegation_and_subagent_prefixes_by_default() {
        let delegated = "<t3_code_instructions>\nrules\n</t3_code_instructions>\n\n<user_request>\n[T3 Code: the agent in T3 thread \"e342a1b4-3019-4aa5-bb9a-04b0c0dcb154\" sent this message, not the user.]\n\nAct as the implementation sub-agent for this task.\n\n/status\n</user_request><runtime_info>harness</runtime_info>";
        let parsed = parse_t3_prompt_with_options(delegated, false);
        assert_eq!(parsed.text, "/status");
        assert_eq!(
            parsed.delegated_from.as_deref(),
            Some("e342a1b4-3019-4aa5-bb9a-04b0c0dcb154")
        );
        assert_eq!(parsed.subagent_role.as_deref(), Some("implementation"));

        // Reverse order (Act as before [T3 Code: ...]) without XML wrapper also works.
        let bare = "Act as a research sub-agent for this task.\n[T3 Code: the agent in T3 thread \"thr-99\" sent this message, not the user.]\n\n내일 일정 알려줘";
        let parsed_bare = parse_t3_prompt_with_options(bare, false);
        assert_eq!(parsed_bare.text, "내일 일정 알려줘");
        assert_eq!(parsed_bare.delegated_from.as_deref(), Some("thr-99"));
        assert_eq!(parsed_bare.subagent_role.as_deref(), Some("research"));
    }

    #[test]
    fn keeps_delegation_header_when_flag_enabled() {
        let delegated = "<user_request>\n[T3 Code: the agent in T3 thread \"thr-42\" sent this message, not the user.]\n\nAct as the general sub-agent for this task.\n\n안녕\n</user_request><runtime_info>info</runtime_info>";
        let parsed = parse_t3_prompt_with_options(delegated, true);
        assert!(
            parsed
                .text
                .starts_with("[T3 Code: the agent in T3 thread \"thr-42\"")
        );
        assert!(
            parsed
                .text
                .contains("Act as the general sub-agent for this task.")
        );
        assert!(parsed.text.ends_with("안녕"));
        assert_eq!(parsed.delegated_from.as_deref(), Some("thr-42"));
        assert_eq!(parsed.subagent_role.as_deref(), Some("general"));
    }

    #[test]
    fn does_not_false_positive_on_mid_text_harness_tags_or_normal_act_as() {
        let mid_runtime = "왜 내 메시지에 <runtime_info>abc</runtime_info>가 들어가?";
        let parsed = parse_t3_prompt_with_options(mid_runtime, false);
        assert_eq!(parsed.text, mid_runtime);
        assert_eq!(parsed.delegated_from, None);
        assert_eq!(parsed.subagent_role, None);

        let mention_open = "<t3_code_instructions>가 뭐야?";
        assert_eq!(
            parse_t3_prompt_with_options(mention_open, false).text,
            mention_open
        );

        let leading_runtime_question = "<runtime_info>test</runtime_info> 이게 뭐야?";
        assert_eq!(
            parse_t3_prompt_with_options(leading_runtime_question, false).text,
            leading_runtime_question
        );

        let inside_user_request = "<t3_code_instructions>rules</t3_code_instructions>\n<user_request>\n왜 <runtime_info>abc</runtime_info>가 나와?\n</user_request><runtime_info>real harness</runtime_info>";
        assert_eq!(
            parse_t3_prompt_with_options(inside_user_request, false).text,
            "왜 <runtime_info>abc</runtime_info>가 나와?"
        );

        let normal_act_as = "Act as a friendly chef and give me a kimchi jjigae recipe.";
        let parsed_chef = parse_t3_prompt_with_options(normal_act_as, false);
        assert_eq!(parsed_chef.text, normal_act_as);
        assert_eq!(parsed_chef.subagent_role, None);
    }

    #[test]
    fn normalizes_korean_and_international_phone_numbers() {
        assert_eq!(
            normalize_phone("010-1234-5678").as_deref(),
            Some("+821012345678")
        );
        assert_eq!(
            normalize_phone("+1 (415) 555-0132").as_deref(),
            Some("+14155550132")
        );
        assert_eq!(normalize_phone("1234"), None);
    }
}
