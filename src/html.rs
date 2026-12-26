//! Event descriptions. Google's own editor writes HTML (bold, lists, links), other apps plain
//! text. Here they're shown and edited as text. Whatever was formatted stays formatted, except
//! for the part that was changed.

use crate::model::is_web_link;

/// A character that's shown, and the part of the HTML it comes from.
#[derive(Clone, Copy)]
struct Piece {
    c: char,
    from: usize,
    to: usize,
}

struct Read {
    text: Vec<Piece>,
    /// There's nothing but text in it.
    plain: bool,
}

struct Tag<'a> {
    /// In lower case, "" for a comment.
    name: String,
    close: bool,
    /// All of it, with its < and >.
    all: &'a str,
}

/// The tag `s` starts with. A "<" that begins nothing of that kind is just text ("a < b",
/// "<me@example.com>").
fn tag(s: &str) -> Option<Tag<'_>> {
    if s.starts_with("<!--") {
        let end = s.find("-->").map_or(s.len(), |e| e + 3);
        return Some(Tag { name: String::new(), close: false, all: &s[..end] });
    }
    let rest = s.strip_prefix('<')?;
    let close = rest.starts_with('/');
    let rest = &rest[close as usize..];
    let n = rest.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(rest.len());
    let after = rest[n..].chars().next()?;
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) || !(after.is_whitespace() || matches!(after, '>' | '/')) {
        return None;
    }
    // (a > can be in a quoted address)
    let mut quote = None;
    for (i, c) in s.char_indices().skip(1) {
        match (quote, c) {
            (Some(q), _) if q == c => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(Tag { name: rest[..n].to_ascii_lowercase(), close, all: &s[..=i] }),
            _ => {}
        }
    }
    None
}

/// The character `s` starts with, written as "&amp;" or "&#38;", and how long that is.
fn entity(s: &str) -> Option<(char, usize)> {
    let name = s.strip_prefix('&')?;
    let end = name.char_indices().take(10).find(|x| x.1 == ';')?.0;
    let name = &name[..end];
    let c = if let Some(n) = name.strip_prefix('#') {
        let n = match n.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => n.parse().ok()?,
        };
        char::from_u32(n).filter(|c| *c != '\0')?
    } else {
        match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            "nbsp" => ' ',
            "ndash" => '–',
            "mdash" => '—',
            "hellip" => '…',
            "lsquo" => '‘',
            "rsquo" => '’',
            "ldquo" => '“',
            "rdquo" => '”',
            "laquo" => '«',
            "raquo" => '»',
            "bull" => '•',
            "middot" => '·',
            "times" => '×',
            "deg" => '°',
            "euro" => '€',
            "pound" => '£',
            "copy" => '©',
            "reg" => '®',
            "trade" => '™',
            "rarr" => '→',
            "larr" => '←',
            "lrm" => '\u{200e}',
            "rlm" => '\u{200f}',
            _ => return None,
        }
    };
    Some((if c == '\u{a0}' { ' ' } else { c }, end + 2))
}

/// Tags that only change how the words in them look.
fn is_inline(name: &str) -> bool {
    matches!(name, "a" | "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "span" | "font" | "small" | "big" | "code" | "sub" | "sup" | "mark")
}

fn read(html: &str) -> Read {
    let mut out: Vec<Piece> = vec![];
    let mut plain = true;
    // the lists we're in, and how many entries a numbered one has so far
    let mut lists: Vec<Option<usize>> = vec![];
    // at the start of a paragraph or the like, where spaces mean nothing
    let mut fresh = false;
    let mut i = 0;
    while let Some(c) = html[i..].chars().next() {
        let rest = &html[i..];
        if let Some(t) = tag(rest) {
            plain = false;
            let mut to = i + t.all.len();
            let line = |out: &mut Vec<Piece>| {
                if out.last().is_some_and(|p| p.c != '\n') {
                    out.push(Piece { c: '\n', from: i, to });
                }
            };
            match t.name.as_str() {
                "br" => out.push(Piece { c: '\n', from: i, to }),
                "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "tr" | "table" | "blockquote" | "pre" | "hr" | "ul" | "ol" | "li" => {
                    line(&mut out);
                    fresh = true;
                    match (t.name.as_str(), t.close) {
                        ("ul", false) => lists.push(None),
                        ("ol", false) => lists.push(Some(0)),
                        ("ul" | "ol", true) => _ = lists.pop(),
                        ("li", false) => {
                            let deep = "  ".repeat(lists.len().saturating_sub(1));
                            let mark = match lists.last_mut() {
                                Some(Some(n)) => {
                                    *n += 1;
                                    format!("{deep}{n}. ")
                                }
                                _ => format!("{deep}• "),
                            };
                            out.extend(mark.chars().map(|c| Piece { c, from: to, to }));
                        }
                        _ => {}
                    }
                }
                "td" | "th" if t.close => out.push(Piece { c: ' ', from: i, to }),
                "script" | "style" | "title" if !t.close => {
                    let end = format!("</{}", t.name);
                    to = html[to..].to_ascii_lowercase().find(&end).map_or(html.len(), |e| to + e);
                }
                _ => {}
            }
            i = to;
            continue;
        }
        let (c, len) = match entity(rest) {
            Some(e) => {
                plain = false;
                e
            }
            None => (c, c.len_utf8()),
        };
        if !(fresh && c.is_whitespace()) && c != '\r' {
            fresh = false;
            out.push(Piece { c, from: i, to: i + len });
        }
        i += len;
    }
    let end = out.iter().rposition(|p| !p.c.is_whitespace()).map_or(0, |e| e + 1);
    out.truncate(end);
    let start = out.iter().position(|p| !p.c.is_whitespace()).unwrap_or(0);
    out.drain(..start);
    Read { text: out, plain }
}

/// A description as text.
pub fn strip_html(html: &str) -> String {
    read(html).text.iter().map(|p| p.c).collect()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\n', "<br>")
}

/// Text as a description. (Google would take "<b" or "&lt;" in it for HTML.)
pub fn from_text(text: &str) -> String {
    let text = text.trim();
    if strip_html(text) == text { text.to_string() } else { escape(text) }
}

/// The description after its text was changed to `new`.
pub fn edit(html: &str, new: &str) -> String {
    let new: Vec<char> = new.trim().chars().filter(|c| *c != '\r').collect();
    let old = read(html);
    if old.text.iter().map(|p| p.c).eq(new.iter().copied()) {
        return html.to_string();
    }
    let text: String = new.iter().collect();
    if old.plain || new.is_empty() || old.text.is_empty() {
        return from_text(&text);
    }
    // the same before and after it
    let before = old.text.iter().zip(&new).take_while(|(p, c)| p.c == **c).count();
    let most = old.text.len().min(new.len()) - before;
    let after = old.text.iter().rev().zip(new.iter().rev()).take(most).take_while(|(p, c)| p.c == **c).count();
    let put = escape(&new[before..new.len() - after].iter().collect::<String>());
    let part = |r: &Read| {
        let a = if before > 0 { r.text[before - 1].to } else { r.text[0].from };
        let b = if after > 0 { r.text[r.text.len() - after].from } else { r.text[r.text.len() - 1].to };
        (a, b.max(a))
    };
    // an address that was changed must not lead to the old one
    let html = without_links(html, part(&old));
    let (a, mut b) = part(&read(&html));
    // (text added after a bold word or a link isn't part of it)
    if a == b {
        while let Some(t) = tag(&html[b..]).filter(|t| t.close && is_inline(&t.name)) {
            b += t.all.len();
        }
    }
    for pairs in [true, false] {
        let new = format!("{}{}{}", &html[..a], replace(&html[a..b], &put, pairs), &html[b..]);
        if read(&new).text.iter().map(|p| p.c).eq(text.chars()) {
            return new;
        }
    }
    from_text(&text)
}

/// Puts text in the place of what's shown for a part of the HTML. Its tags stay, or everything
/// after it would look different. Without `pairs`, those that end again (or begin again) in this
/// part go, too: a list entry that was deleted.
fn replace(html: &str, put: &str, pairs: bool) -> String {
    let (mut tags, mut at): (Vec<Tag>, Option<usize>) = (vec![], None);
    let mut i = 0;
    while let Some(c) = html[i..].chars().next() {
        match tag(&html[i..]) {
            Some(t) => {
                i += t.all.len();
                if matches!(t.name.as_str(), "br" | "") {
                    at = at.or(Some(tags.len()));
                    continue;
                }
                match tags.last() {
                    Some(l) if !pairs && l.name == t.name && l.close != t.close => {
                        tags.pop();
                        at = at.map(|a| a.min(tags.len()));
                    }
                    _ => tags.push(t),
                }
            }
            None => {
                at = at.or(Some(tags.len()));
                i += c.len_utf8();
            }
        }
    }
    let at = at.unwrap_or_else(|| tags.iter().take_while(|t| t.close && is_inline(&t.name)).count());
    let all = |t: &[Tag]| t.iter().map(|t| t.all).collect::<String>();
    format!("{}{put}{}", all(&tags[..at]), all(&tags[at..]))
}

/// Takes away links that show their address, if a change (from `a` to `b`) is in there. (Google
/// makes links of addresses by itself.)
fn without_links(html: &str, (a, b): (usize, usize)) -> String {
    let mut out = String::new();
    // an open link: where it begins and what's in it
    let mut open: Option<(usize, usize)> = None;
    let mut i = 0;
    while let Some(c) = html[i..].chars().next() {
        let Some(t) = tag(&html[i..]) else {
            out.push(c);
            i += c.len_utf8();
            continue;
        };
        if t.name == "a" && !t.close {
            open = Some((out.len(), i + t.all.len()));
        }
        let mut keep = true;
        if let Some((start, inside)) = open.filter(|_| t.name == "a" && t.close) {
            let shown = strip_html(&html[inside..i]);
            let first = tag(&out[start..]).map_or("", |t| t.all);
            let address = is_web_link(&shown) || !shown.is_empty() && first.contains(&shown);
            if address && a < i && b > inside {
                keep = false;
                let end = start + first.len();
                out.replace_range(start..end, "");
            }
            open = None;
        }
        if keep {
            out.push_str(t.all);
        }
        i += t.all.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_google_writes() {
        for (html, text) in [
            ("a<br>b &amp; <b>c</b>", "a\nb & c"),
            ("plain\n\ntwo  spaces", "plain\n\ntwo  spaces"),
            // not tags at all
            ("Price < 100 and > 50, I <3 it", "Price < 100 and > 50, I <3 it"),
            ("Dan <dan@example.com>, see <https://example.com/a>", "Dan <dan@example.com>, see <https://example.com/a>"),
            ("if a<b then", "if a<b then"),
            // lists
            ("Agenda:<ul><li>One</li><li>Two <i>x</i></li></ul>Bye", "Agenda:\n• One\n• Two x\nBye"),
            ("<OL><LI>One</LI>\n  <LI>Two<ul><li>deep</li></ul></LI></OL>", "1. One\n2. Two\n  • deep"),
            // paragraphs, whatever is between them
            ("<p>a</p>\n<p>b</p><div>c</div><div><br></div><div>d</div>", "a\nb\nc\n\nd"),
            ("<table><tr><td>1</td><td>2</td></tr></table>", "1 2"),
            // characters in other words
            ("&#8217;&#x2019;&nbsp;&hellip;&quot;&#39; AT&T &unknown; R&D;", "’’ …\"' AT&T &unknown; R&D;"),
            ("<style>p { color: red }</style>x<!-- <b> not this -->y", "xy"),
            ("<a href=\"https://x.io/?a=1>2\">Join</a> now", "Join now"),
            ("שלום<br/><b>עולם</b>", "שלום\nעולם"),
            ("", ""),
            ("  <br> ", ""),
            ("&#0;&#99999999;", "&#0;&#99999999;"),
        ] {
            assert_eq!(strip_html(html), text, "{html}");
        }
    }

    #[test]
    fn typed_text_arrives_as_typed() {
        for text in ["", "just text", "a < b", "R&D and AT&T", "one\ntwo", "use <b> for bold", "&amp; is written &amp;amp;", "<p>\nx", "שלום\nעולם"] {
            let html = from_text(text);
            assert_eq!(strip_html(&html), text, "{html}");
        }
        assert_eq!(from_text("one\ntwo & three"), "one\ntwo & three", "nothing to escape");
        assert_eq!(from_text(" <i>\nx "), "&lt;i&gt;<br>x");
    }

    #[test]
    fn changing_text_keeps_the_formatting() {
        let zoom = "<b>Join</b> here: <a href=\"https://zoom.us/j/1\">the call</a><br><ul><li>One</li><li>Two</li></ul>";
        assert_eq!(strip_html(zoom), "Join here: the call\n• One\n• Two");
        let cases = [
            // nothing changed
            ("Join here: the call\n• One\n• Two", zoom.to_string()),
            // at the end, in the middle, at the start
            ("Join here: the call\n• One\n• Two!", zoom.replace("Two", "Two!")),
            ("Join here: the call\n• One\n• Two\nBring < 3 cakes", zoom.replace("Two", "Two<br>Bring &lt; 3 cakes")),
            ("Join here: the big call\n• One\n• Two", zoom.replace("the call", "the big call")),
            ("Please Join here: the call\n• One\n• Two", zoom.replace("Join", "Please Join")),
            // a word next to a bold one isn't bold
            ("Join us here: the call\n• One\n• Two", zoom.replace("</b> here", "</b> us here")),
            // an entry less
            ("Join here: the call\n• One", zoom.replace("<li>Two</li>", "")),
        ];
        for (new, html) in cases {
            let got = edit(zoom, new);
            assert_eq!(strip_html(&got), new);
            assert_eq!(got, html, "{new}");
        }
    }

    #[test]
    fn a_changed_address_is_not_the_old_link() {
        let d = "See <a href=\"https://a.com/x\">https://a.com/x</a> and <a href=\"https://b.com\">this</a>";
        assert_eq!(edit(d, "See https://a.com/y and this"), "See https://a.com/y and <a href=\"https://b.com\">this</a>");
        // text after it doesn't belong to it
        assert_eq!(edit(d, "See https://a.com/x (new) and this"), d.replace("</a> and", "</a> (new) and"));
        assert_eq!(edit(d, "See https://a.com/x! and this"), d.replace("</a> and", "</a>! and"));
        // the words of a link can change
        assert_eq!(edit(d, "See https://a.com/x and that"), d.replace("this", "that"));
        let end = "Go to <a href=\"https://a.com\">https://a.com</a>";
        assert_eq!(edit(end, "Go to https://a.com\nThen home"), format!("{end}<br>Then home"));
    }

    #[test]
    fn any_change_arrives() {
        // whatever is done to it, what was typed is what's there afterwards
        let start = "<p>Hello <b>big <i>old</i></b> world</p>\n<ul><li>a &amp; b</li><li><a href='https://x.io'>https://x.io</a></li></ul><div>end&nbsp;of it</div>";
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n.max(1)
        };
        for _ in 0..3000 {
            let mut html = start.to_string();
            for _ in 0..4 {
                let mut text: Vec<char> = strip_html(&html).chars().collect();
                let a = next(text.len() + 1);
                let b = (a + next(9)).min(text.len());
                let put = ["", "x", "\n", " <b> ", "&", "\n• ", "שלום", "two words"][next(8)];
                text.splice(a..b, put.chars());
                let text: String = text.into_iter().collect();
                html = edit(&html, &text);
                assert_eq!(strip_html(&html), text.trim(), "{html}");
            }
        }
    }
}
