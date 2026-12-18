use std::ops::Range;

fn markers(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    text.match_indices("[[BD_").filter_map(|(start, _)| {
        let bytes = text.as_bytes().get(start + 5..)?;
        if !matches!(bytes, [b'F' | b'L' | b'R', b'_', b'0'..=b'9', ..]) {
            return None;
        }
        let digits = bytes[2..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        bytes[2 + digits..]
            .starts_with(b"]]")
            .then_some(start..start + 9 + digits)
    })
}

struct Character {
    offset: usize,
    value: char,
    in_marker: bool,
    inside_marker: bool,
}

fn characters(text: &str) -> impl Iterator<Item = Character> + '_ {
    let mut markers = markers(text).peekable();
    text.char_indices().map(move |(offset, value)| {
        if markers.peek().is_some_and(|marker| offset >= marker.end) {
            markers.next();
        }
        let marker = markers.peek().filter(|marker| marker.contains(&offset));
        Character {
            offset,
            value,
            in_marker: marker.is_some(),
            inside_marker: marker.is_some_and(|marker| marker.start < offset),
        }
    })
}

fn sentence_end(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '。' | '！' | '？' | '؟' | '।' | '…')
}

fn closing_punctuation(ch: char) -> bool {
    matches!(
        ch,
        '"' | '\'' | '”' | '’' | '»' | '」' | '』' | '）' | '】' | '》' | ')' | ']' | '}'
    )
}

fn grapheme_extension(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff
        | 0x200c..=0x200d | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f
        | 0x1f3fb..=0x1f3ff | 0xe0100..=0xe01ef)
}

fn safe_between(left: char, right: char) -> bool {
    let regional = |ch: char| matches!(ch as u32, 0x1f1e6..=0x1f1ff);
    left != '\u{200d}' && !grapheme_extension(right) && !(regional(left) && regional(right))
}

fn ends_sentence_before(chars: &[Character], boundary: usize, right: char) -> bool {
    let mut tail = chars[..boundary].iter().rev().map(|ch| ch.value);
    let Some(last) = tail.find(|ch| !closing_punctuation(*ch)) else {
        return false;
    };
    sentence_end(last)
        && !(last == '.'
            && right.is_ascii_digit()
            && tail.next().is_some_and(|ch| ch.is_ascii_digit()))
}

/// Divide at a balanced, Unicode-safe boundary. The middle slice is any whitespace
/// removed from the two requests, so joining these three slices gives the original.
pub(super) fn split(text: &str) -> Option<(&str, &str, &str)> {
    let chars: Vec<_> = characters(text).collect();
    let is_content = |ch: &Character| !ch.in_marker && ch.value.is_alphanumeric();
    let first_content = chars.iter().position(is_content)?;
    let last_content = chars.iter().rposition(is_content)?;
    if first_content == last_content {
        return None;
    }

    let mut best = None;
    for left in first_content + 1..=last_content {
        if chars[left].inside_marker || chars[left - 1].value.is_whitespace() {
            continue;
        }
        let right = left
            + chars[left..]
                .iter()
                .position(|ch| !ch.value.is_whitespace())?;
        if right > last_content || !safe_between(chars[left - 1].value, chars[right].value) {
            continue;
        }
        let distance = (left + right).abs_diff(chars.len());
        let rank = if distance <= chars.len() / 3
            && ends_sentence_before(&chars, left, chars[right].value)
        {
            0
        } else if distance <= chars.len() * 2 / 5 && left != right {
            1
        } else {
            2
        };
        let score = (rank, distance);
        if best.is_none_or(|(previous, _, _)| score < previous) {
            best = Some((score, chars[left].offset, chars[right].offset));
        }
    }

    best.map(|(_, left, right)| (&text[..left], &text[left..right], &text[right..]))
}

fn units(ch: char) -> usize {
    if !ch.is_alphanumeric() {
        return 0;
    }
    // One ideograph often carries about as much content as several Latin letters.
    // Kana, Hangul and common Southeast Asian scripts need a smaller adjustment.
    match ch as u32 {
        0x3400..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af => 3,
        0x0e00..=0x0eff
        | 0x1000..=0x109f
        | 0x1780..=0x17ff
        | 0x3040..=0x30ff
        | 0x31f0..=0x31ff
        | 0x1100..=0x11ff
        | 0x3130..=0x318f
        | 0xac00..=0xd7af => 2,
        _ => 1,
    }
}

struct TextShape {
    value: usize,
    end: Option<char>,
    last_word: String,
}

fn shape(text: &str) -> TextShape {
    let visible: String = characters(text)
        .filter(|ch| !ch.in_marker)
        .map(|ch| ch.value)
        .collect();
    let end = visible
        .chars()
        .rev()
        .find(|&ch| !ch.is_whitespace() && !closing_punctuation(ch));
    let last_word = visible
        .trim_end_matches(|ch: char| !ch.is_alphabetic())
        .rsplit(|ch: char| !ch.is_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    TextShape {
        value: visible.chars().map(units).sum(),
        end,
        last_word,
    }
}

/// A conservative fallback for services that do not provide a completion reason.
/// It estimates relative content in different scripts and ignores protected anchors.
pub(super) fn looks_incomplete(source: &str, reply: &str, after_split: bool) -> bool {
    let source = shape(source);
    let minimum = if after_split { 72 } else { 220 };
    if source.value < minimum {
        return false;
    }
    let reply = shape(reply);
    let ratio = reply.value as f64 / source.value as f64;
    if ratio < 0.27 {
        return true;
    }

    if source.value < 220
        || !source.end.is_some_and(sentence_end)
        || reply.end.is_some_and(sentence_end)
    {
        return false;
    }
    let dangling = reply.end.is_some_and(|ch| {
        matches!(
            ch,
            ',' | ';' | ':' | '-' | '—' | '(' | '[' | '{' | '，' | '、' | '；' | '：' | '（' | '【'
        )
    }) || matches!(
        reply.last_word.as_str(),
        "and"
            | "or"
            | "but"
            | "because"
            | "the"
            | "a"
            | "to"
            | "of"
            | "in"
            | "with"
            | "for"
            | "from"
            | "as"
            | "which"
            | "that"
    );
    ratio < if dangling { 0.59 } else { 0.47 }
}

/// Strip Zotero `[[中文|English]]` term markup (keeping only the translated term)
/// and `<sN>` / `</sN>` alignment tags so length comparisons reflect actual prose.
fn strip_annotations_and_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if rest.starts_with("[[") {
            if let Some(end) = rest[2..].find("]]") {
                let inner = &rest[2..2 + end];
                if let Some(sep) = inner.find('|').or_else(|| inner.find('｜')) {
                    out.push_str(inner[..sep].trim());
                } else if !inner.starts_with("BD_") {
                    out.push_str(inner);
                }
                rest = &rest[2 + end + 2..];
                continue;
            }
        }
        if rest.starts_with("<s") || rest.starts_with("</s") {
            if let Some(gt) = rest.find('>') {
                let tag = &rest[..=gt];
                let inner = tag
                    .trim_start_matches("</s")
                    .trim_start_matches("<s")
                    .trim_end_matches('>');
                if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                    rest = &rest[gt + 1..];
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// Conservative detector for instruction hijacking (answering/chatting instead of translating)
/// or extreme runaway hallucinated expansion.
pub(super) fn looks_unfaithful(source: &str, reply: &str) -> bool {
    let clean_reply = strip_annotations_and_tags(reply);
    let trimmed = clean_reply.trim();
    if trimmed.is_empty() {
        return false;
    }

    let lower_reply = trimmed.to_ascii_lowercase();
    let lower_source = source.to_ascii_lowercase();

    // 1. Conversational AI preambles / refusals that never belong in a faithful translation.
    let chat_prefixes = [
        "好的，以下是",
        "以下是翻译",
        "以下是译文",
        "以下是该段",
        "译文如下：",
        "翻译如下：",
        "当然，以下是",
        "sure, here",
        "here is the translation",
        "certainly, here",
        "as an ai",
    ];
    if chat_prefixes
        .iter()
        .any(|prefix| trimmed.starts_with(prefix) || lower_reply.starts_with(prefix))
    {
        return true;
    }

    // 2. Unprompted meta-notes / fabricated summaries appended by an off-track model.
    if (trimmed.contains("\n请注意：") || trimmed.contains("\n\n请注意："))
        && !lower_source.contains("note")
    {
        return true;
    }
    if (trimmed.contains("\n综上所述") || trimmed.contains("\n\n综上所述"))
        && !lower_source.contains("summary")
        && !lower_source.contains("conclusion")
        && !lower_source.contains("summarize")
        && !lower_source.contains("sum up")
    {
        return true;
    }

    // 3. Extreme runaway expansion (e.g. turning a formula or sentence fragment into an essay).
    let clean_source = strip_annotations_and_tags(source);
    let src_shape = shape(&clean_source);
    if src_shape.value < 40 {
        return false;
    }
    let rep_shape = shape(&clean_reply);
    let ratio = rep_shape.value as f64 / src_shape.value as f64;
    if ratio > 4.5 {
        return true;
    }
    let src_lines = clean_source.lines().filter(|l| !l.trim().is_empty()).count();
    let rep_lines = clean_reply.lines().filter(|l| !l.trim().is_empty()).count();
    ratio > 3.2 && rep_lines >= src_lines + 3
}

/// Verify that every protected `[[BD_F_N]]`, `[[BD_L_N]]`, `[[BD_R_N]]` marker
/// present in `source` is preserved in `reply`.
pub(super) fn missing_protected_markers(source: &str, reply: &str) -> bool {
    for range in markers(source) {
        let token = &source[range];
        if !reply.contains(token) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{looks_incomplete, looks_unfaithful, missing_protected_markers, split};

    #[test]
    fn splits_on_nearby_sentence_and_preserves_separator() {
        let text = "  First sentence ends here. \t\nSecond sentence follows.  ";
        assert_eq!(
            split(text),
            Some((
                "  First sentence ends here.",
                " \t\n",
                "Second sentence follows.  "
            ))
        );

        let text = "The left has more than one word and the right has several words as well";
        let (left, separator, right) = split(text).unwrap();
        assert_eq!(separator, " ");
        assert!((left.len() as f64 / text.len() as f64 - 0.5).abs() < 0.1);
        assert_eq!([left, separator, right].concat(), text);
    }

    #[test]
    fn preserves_every_protected_token_and_requires_content_on_each_side() {
        let text = "甲乙丙丁[[BD_L_123]][[BD_F_9]]辰巳午未[[BD_R_123]]";
        let (left, separator, right) = split(text).unwrap();
        assert_eq!([left, separator, right].concat(), text);
        for token in ["[[BD_L_123]]", "[[BD_F_9]]", "[[BD_R_123]]"] {
            assert!(left.contains(token) || right.contains(token));
        }
        assert_eq!(split("[[BD_L_26]] [[BD_F_205]] 字 [[BD_R_26]]"), None);
        assert_eq!(split(" \t。!  "), None);
    }

    #[test]
    fn splits_unspaced_text_without_breaking_common_graphemes() {
        let text = "春雨渐浓。河岸的灯在远处闪烁。";
        let (left, separator, right) = split(text).unwrap();
        assert_eq!(left, "春雨渐浓。");
        assert_eq!(separator, "");
        assert_eq!([left, separator, right].concat(), text);

        for (text, joined) in [("甲乙丙a\u{301}丁戊己", "a\u{301}"), ("abc👩‍🔬def", "👩‍🔬")]
        {
            let (left, separator, right) = split(text).unwrap();
            assert!(left.contains(joined) || right.contains(joined));
            assert_eq!([left, separator, right].concat(), text);
        }
    }

    #[test]
    fn detects_short_dangling_replies_without_punishing_normal_compression() {
        let sentence =
            "The observation confirmed two separate events and researchers recorded each result. ";
        let english = sentence.repeat(10);
        let chinese = "观测证实两件事各自发生，研究人员记录了每一项结果。".repeat(10);
        assert!(!looks_incomplete(&english, &chinese, false));
        assert!(!looks_incomplete(&chinese, &english, false));
        assert!(!looks_incomplete(&english, &sentence.repeat(4), false));
        assert!(looks_incomplete(&english, "研究人员记录了结果。", false));
        assert!(looks_incomplete(
            &english,
            &(sentence.repeat(5) + "The"),
            false
        ));
        assert!(!looks_incomplete("This is a short label", "短标签", false));
        assert!(!looks_incomplete(
            "English label",
            &"[[BD_F_271]] ".repeat(50),
            false,
        ));
    }

    #[test]
    fn requires_clear_disproportion_in_an_already_split_short_piece() {
        let source = "The team observed three distinct changes in temperature and recorded measurements throughout the afternoon.";
        assert!(looks_incomplete(source, "温", true));
        assert!(!looks_incomplete(source, "温", false));
        assert!(!looks_incomplete(
            source,
            "Measurements were recorded and",
            true
        ));
    }

    #[test]
    fn detects_instruction_hijacking_and_runaway_hallucinations() {
        let formula_source = "The direct stimulus is { max(0.55,1 - d_i(t)/12), threat visible, z_i(t) = (3) 0, otherwise,";
        let hallucinated = "直接的刺激因素为：\n`{ max(0.55, 1 - d_i(t)/12), }`\n其中：\n- `d_i(t)` 表示某种威胁程度。\n- `1 - d_i(t)/12` 表示影响强度。\n\n综上所述，系统的反应强度取决于多个因素的综合影响。";
        assert!(looks_unfaithful(formula_source, hallucinated));

        let normal_source = "The simulator updates fear through the neighborhood stimulus in Eq. (4).";
        let normal_zh = "模拟器通过公式 (4) 中的[[邻域刺激|neighborhood stimulus]]更新恐惧状态。";
        assert!(!looks_unfaithful(normal_source, normal_zh));

        assert!(looks_unfaithful(
            "Keywords and text body.",
            "好的，以下是您需要的翻译：关键词和正文。"
        ));
        assert!(missing_protected_markers(
            "where [[BD_F_1]] is the radius.",
            "其中半径为 R。"
        ));
        assert!(!missing_protected_markers(
            "where [[BD_F_1]] is the radius.",
            "其中 [[BD_F_1]] 是半径。"
        ));
    }
}
