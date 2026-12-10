use std::borrow::Cow;

const OPEN: &str = "<anno";
const CLOSE: &str = "</anno>";
const NOTES: &str = "<annotations";
const NOTES_CLOSE: &str = "</annotations>";
const TITLE: &str = "data-title=\"";
const NOTE_LABEL: &str = "Note: ";

pub fn strip_annotations(text: &str) -> (Cow<'_, str>, usize) {
    if !text.contains(OPEN) {
        return (Cow::Borrowed(text), 0);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut stripped = 0;
    while let Some(at) = rest.find(OPEN) {
        out.push_str(&rest[..at]);
        let from = &rest[at..];
        match element(from) {
            Some((kept, used)) => {
                out.push_str(&kept);
                rest = &from[used..];
                stripped += 1;
            }
            None => {
                out.push_str(OPEN);
                rest = &from[OPEN.len()..];
            }
        }
    }
    out.push_str(rest);
    if stripped == 0 {
        return (Cow::Borrowed(text), 0);
    }
    (Cow::Owned(out), stripped)
}

fn ends_tag_name(rest: &str) -> bool {
    rest.chars().next().is_some_and(|c| c == '>' || c.is_whitespace())
}

fn element(from: &str) -> Option<(String, usize)> {
    if let Some(rest) = from.strip_prefix(NOTES) {
        if !ends_tag_name(rest) {
            return None;
        }
        let close = from.find(NOTES_CLOSE)?;
        let content = &from[from[..close].find('>')? + 1..close];
        let note = plain_text(content, " ");
        let note = note.split_whitespace().collect::<Vec<_>>().join(" ");
        let kept = if note.is_empty() { String::new() } else { format!("{NOTE_LABEL}{note}") };
        return Some((kept, close + NOTES_CLOSE.len()));
    }
    if !ends_tag_name(&from[OPEN.len()..]) {
        return None;
    }
    let close = from.find(CLOSE)?;
    let head = &from[..close];
    let tag_end = head.find("\">").map(|i| i + 1).or_else(|| head.find('>'))?;
    let inner = &head[tag_end + 1..];
    Some((visible_text(&head[..tag_end], inner).to_string(), close + CLOSE.len()))
}

fn visible_text<'a>(tag: &str, inner: &'a str) -> &'a str {
    let Some(at) = tag.find(TITLE) else {
        return inner;
    };
    let title = &tag[at + TITLE.len()..];
    let title = plain_text(title.strip_suffix('"').unwrap_or(title), "");
    if !title.is_empty() && inner.starts_with(&title) {
        &inner[..title.len()]
    } else {
        without_badge(inner)
    }
}

fn without_badge(inner: &str) -> &str {
    let trimmed = inner.trim_end();
    let trimmed = trimmed.strip_suffix("</sup>").unwrap_or(trimmed);
    let number = trimmed.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = trimmed.len() - number.len();
    if digits == 0 || digits > 3 {
        return inner;
    }
    number.strip_suffix("<sup>").unwrap_or(number).trim_end()
}

fn plain_text(s: &str, tag_gap: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let is_tag = after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
        match after.find('>') {
            Some(end) if is_tag => {
                out.push_str(tag_gap);
                rest = &after[end + 1..];
            }
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    decode_entities(&out)
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let decoded = after.find(';').filter(|&end| end <= 8).and_then(|end| {
            let c = match &after[..end] {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                name => name.strip_prefix('#').and_then(|n| {
                    match n.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => n.parse().ok(),
                    }
                    .and_then(char::from_u32)
                }),
            }?;
            Some((c, end + 1))
        });
        match decoded {
            Some((c, used)) => {
                out.push(c);
                rest = &after[used..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(text: &str) -> String {
        strip_annotations(text).0.into_owned()
    }

    #[test]
    fn the_comment_count_goes_and_the_text_stays() {
        assert_eq!(
            strip(r#"<anno data-annotation-id="dd68e13d" data-title="[Combat Power: 2,442,006 (+11,780,988)]">[Combat Power: 2,442,006 (+11,780,988)]1</anno>"#),
            "[Combat Power: 2,442,006 (+11,780,988)]"
        );
        assert_eq!(
            strip(r#"The room moved with the tension of a nation at <anno data-annotation-id="cfae31aa" data-title="DEFCON 2">DEFCON 21</anno>. Every agent knew."#),
            "The room moved with the tension of a nation at DEFCON 2. Every agent knew."
        );
        assert_eq!(
            strip(r#"Creator Share (70%): ~$<anno data-annotation-id="cb664eed" data-title="6.31B">6.31B1</anno>"#),
            "Creator Share (70%): ~$6.31B"
        );
    }

    #[test]
    fn titles_holding_markup_or_entities_still_line_up() {
        assert_eq!(
            strip(r#"<anno data-annotation-id="66f19c75" data-title="<strong>[Cost: 7 CA]</strong> ">[Cost: 7 CA] 1</anno>"#).trim_end(),
            "[Cost: 7 CA]"
        );
        assert_eq!(
            strip(r#"<anno data-annotation-id="39ad04be" data-title="[Resource Points: 3,262 -&gt; 3,327]">[Resource Points: 3,262 -> 3,327]1</anno>"#),
            "[Resource Points: 3,262 -> 3,327]"
        );
        assert_eq!(
            strip(r#"<anno data-annotation-id="29ed3829" data-title="Grey summoned <strong>Origin Breaker</strong>. It grew.">Grey summoned Origin Breaker. It grew.1</anno>"#),
            "Grey summoned Origin Breaker. It grew."
        );
    }

    #[test]
    fn quotes_the_site_forgot_to_escape_do_not_lose_the_dialogue() {
        assert_eq!(
            strip(r#"<anno data-annotation-id="ee123da6" data-title=""..."">"..." 1 </anno>"#),
            r#""...""#
        );
        assert_eq!(
            strip(r#"<anno data-annotation-id="fa51db6c" data-title=""Around 53 million!" Emilia said. "I’m the strongest now~"">"Around 53 million!" Emilia said. "I’m the strongest now~"1</anno>"#),
            r#""Around 53 million!" Emilia said. "I’m the strongest now~""#
        );
        assert_eq!(
            strip(r#"and for injuring my brother.<anno data-annotation-id="24aedcc1" data-title=""">"<sup>1</anno>"#),
            r#"and for injuring my brother.""#
        );
    }

    #[test]
    fn an_unreadable_title_only_loses_a_trailing_count() {
        assert_eq!(
            strip(r#"<anno data-annotation-id="x" data-title="something else">Real text 1 </anno>"#).trim_end(),
            "Real text"
        );
        assert_eq!(
            strip(r#"<anno data-annotation-id="x" data-title="">Chapter 2024</anno>"#),
            "Chapter 2024"
        );
    }

    #[test]
    fn the_older_form_without_a_title_has_no_count_to_drop() {
        assert_eq!(
            strip(r#"wondering whether to go to Tsinghua University or Peking <anno data-annotation-id="91b1fa1a">University</anno>."#),
            "wondering whether to go to Tsinghua University or Peking University."
        );
        assert_eq!(strip(r#"Level <anno data-annotation-id="x">2</anno>"#), "Level 2");
    }

    #[test]
    fn the_hidden_note_becomes_a_closing_note() {
        assert_eq!(
            strip(r#"<annotations style="display: none;">Leo deals with thousands of Gold Coins, but that doesn&#39;t mean it&#39;s the same for Kendru.</annotations>"#),
            "Note: Leo deals with thousands of Gold Coins, but that doesn't mean it's the same for Kendru."
        );
        assert_eq!(
            strip(r#"<annotations style="display: none;"><li>The two top universities in China.</li></annotations>"#),
            "Note: The two top universities in China."
        );
        assert_eq!(
            strip(r#"<annotations style="display: none;"><li>First.</li><li>Second.</li></annotations>"#),
            "Note: First. Second."
        );
        assert_eq!(strip(r#"<annotations style="display: none;"> </annotations>"#), "");
    }

    #[test]
    fn prose_that_only_looks_similar_is_left_alone() {
        for text in [
            "He was annoyed by the announcement.",
            "x <annoying> y",
            "An <anno data-annotation-id=\"x\"> that never closes",
            "<annotations style=\"display: none;\">never closed either",
            "Keep 3 < 4 & 5 > 2 as written.",
        ] {
            let (kept, count) = strip_annotations(text);
            assert!(matches!(kept, Cow::Borrowed(_)), "{text}");
            assert_eq!(count, 0, "{text}");
        }
    }

    #[test]
    fn every_element_is_counted() {
        let chapter = concat!(
            r#"<anno data-annotation-id="a" data-title="One">One1</anno> and "#,
            r#"<anno data-annotation-id="b" data-title="two">two1</anno>."#,
        );
        assert_eq!(strip_annotations(chapter), (Cow::Owned("One and two.".to_string()), 2));
    }
}
