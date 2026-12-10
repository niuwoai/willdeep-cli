//! MuseTerm 聊天区：在可打开的 HTTP(S) 网址旁渲染 🌐 浏览器图标，点击在系统浏览器打开（#190）。
//!
//! 图标在折行前作为合成装饰字符插到网址紧邻位置，不进入原文 provenance：
//! 1. 用户拖选复制时拿到的是干净网址，不会混进图标；
//! 2. 折行、用户气泡右对齐、等待行插入、流式输出都会自动带动图标坐标，不会错位或遮挡文字；
//! 3. 超长网址折行后，图标仍带着完整 URL。

use super::rendering::source::{SourceLine, SourceRow};
use super::*;
use std::ops::Range;

pub(super) const OPEN_LINK_ICON_CHAR: char = '🌐';
pub(super) const OPEN_LINK_ICON: &str = "🌐";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FoundUrl {
    /// 网址在当前行纯文本中的字节范围（用于给网址本身加下划线）。
    pub(super) range: Range<usize>,
    /// 浏览器图标插入的字节位置（通常是 `range.end`；若网址被 `(...)` / `（...）` 包裹，则贴在右括号之后）。
    pub(super) badge_insert_byte: usize,
    /// 通过校验的可打开 URL。
    pub(super) url: String,
    /// 是否在这个匹配处渲染图标（同一行 `[url](url)` 渲染成 `url (url)` 时只留最后一个图标）。
    pub(super) emit_badge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LinkOnRow {
    pub(super) row: usize,
    pub(super) columns: Range<usize>,
    pub(super) url: String,
}

#[derive(Default)]
pub(super) struct LinkOpenState {
    pub(super) hosted: bool,
    links: Vec<LinkOnRow>,
    badges: Vec<(Rect, usize)>,
    badge_pressed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LinkOpenAction {
    Open(String),
    Consume,
}

impl LinkOpenState {
    pub(super) fn new(hosted: bool) -> Self {
        Self {
            hosted,
            ..Self::default()
        }
    }

    pub(super) fn refresh(&mut self, rows: &[SourceRow]) {
        self.links.clear();
        if !self.hosted {
            return;
        }
        for (row, source_row) in rows.iter().enumerate() {
            for link in &source_row.links {
                self.links.push(LinkOnRow {
                    row,
                    columns: link.columns.clone(),
                    url: link.url.clone(),
                });
            }
        }
    }

    fn badge_rect(app: &App, link: &LinkOnRow) -> Option<Rect> {
        let content = app.transcript_content;
        if content.width == 0 || content.height == 0 {
            return None;
        }
        let offset = app.transcript_render_offset;
        let viewport = app.viewport_height.max(1);
        if link.row < offset || link.row >= offset.saturating_add(viewport) {
            return None;
        }
        let y = content.y + (link.row - offset) as u16;
        if y >= content.bottom() {
            return None;
        }
        let start = u16::try_from(link.columns.start).ok()?;
        let width = u16::try_from(link.columns.end.saturating_sub(link.columns.start)).ok()?;
        if width == 0 {
            return None;
        }
        let x = content.x.checked_add(start)?;
        if x.checked_add(width)? > content.right() {
            return None;
        }
        Some(Rect {
            x,
            y,
            width,
            height: 1,
        })
    }
}

pub(super) fn draw(_frame: &mut ratatui::Frame<'_>, app: &mut App) {
    app.link_open.badges.clear();
    if !app.link_open.hosted || app.link_open.links.is_empty() {
        return;
    }
    for (index, link) in app.link_open.links.iter().enumerate() {
        let Some(rect) = LinkOpenState::badge_rect(app, link) else {
            continue;
        };
        app.link_open.badges.push((rect, index));
    }
}

impl App {
    pub(super) fn handle_link_open_mouse(&mut self, mouse: MouseEvent) -> Option<LinkOpenAction> {
        if !self.link_open.hosted {
            return None;
        }
        if self.link_open.badge_pressed {
            match mouse.kind {
                MouseEventKind::Up(MouseButton::Left) => {
                    self.link_open.badge_pressed = false;
                    return Some(LinkOpenAction::Consume);
                }
                MouseEventKind::Drag(MouseButton::Left) => {
                    return Some(LinkOpenAction::Consume);
                }
                MouseEventKind::Down(_) => {
                    self.link_open.badge_pressed = false;
                }
                _ => {}
            }
        }
        if self.has_open_overlay()
            || (!self.sidebar_rect.is_empty()
                && self.sidebar_rect.contains((mouse.column, mouse.row).into()))
        {
            return None;
        }
        if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
            for (rect, index) in &self.link_open.badges {
                if rect.contains((mouse.column, mouse.row).into())
                    && let Some(link) = self.link_open.links.get(*index)
                {
                    self.pending_chat_click = None;
                    self.link_open.badge_pressed = true;
                    return Some(LinkOpenAction::Open(link.url.clone()));
                }
            }
        }
        None
    }
}

/// 在整段 `Text` 上给每个可打开 HTTP(S) 网址加下划线并紧贴插入 ` 🌐`，
/// 同步更新对应 `SourceLine` 的合成字符与链接坐标。
pub(super) fn decorate_text(text: &mut Text<'static>, sources: &mut [SourceLine]) {
    for (line, source) in text.lines.iter_mut().zip(sources.iter_mut()) {
        decorate_line(line, source);
    }
}

pub(super) fn decorate_line(line: &mut Line<'static>, source: &mut SourceLine) {
    if source.skip_link_decoration {
        return;
    }
    let plain: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    if !plain.contains("http://") && !plain.contains("https://") {
        return;
    }
    let found = find_http_urls(&plain);
    if found.is_empty() {
        return;
    }

    let mut chars: Vec<(char, Style)> = Vec::new();
    for span in &line.spans {
        for ch in span.content.chars() {
            chars.push((ch, span.style));
        }
    }

    let mut byte_to_char = vec![0usize; plain.len() + 1];
    for (char_idx, (byte_idx, ch)) in plain.char_indices().enumerate() {
        byte_to_char[byte_idx] = char_idx;
        byte_to_char[byte_idx + ch.len_utf8()] = char_idx + 1;
    }

    let char_ranges: Vec<Range<usize>> = found
        .iter()
        .map(|item| byte_to_char[item.range.start]..byte_to_char[item.range.end])
        .collect();
    let badges: Vec<(usize, &str)> = found
        .iter()
        .filter(|item| item.emit_badge)
        .map(|item| (byte_to_char[item.badge_insert_byte], item.url.as_str()))
        .collect();

    let mut new_chars: Vec<(char, Style)> = Vec::with_capacity(chars.len() + badges.len() * 3);
    let mut new_source_chars = Vec::with_capacity(chars.len() + badges.len() * 3);
    let mut new_links: Vec<(usize, String)> = Vec::with_capacity(badges.len());
    let mut badge_cursor = 0usize;

    for i in 0..=chars.len() {
        while badge_cursor < badges.len() && badges[badge_cursor].0 == i {
            let url = badges[badge_cursor].1;
            if !new_chars.last().is_some_and(|(ch, _)| ch.is_whitespace()) {
                new_chars.push((' ', Style::default()));
                new_source_chars.push(None);
            }
            let icon_index = new_chars.len();
            new_chars.push((OPEN_LINK_ICON_CHAR, Style::default().fg(Color::Cyan)));
            new_source_chars.push(None);
            new_links.push((icon_index, url.to_owned()));
            if let Some(&(next_ch, _)) = chars.get(i)
                && needs_trailing_space_after_badge(next_ch)
            {
                new_chars.push((' ', Style::default()));
                new_source_chars.push(None);
            }
            badge_cursor += 1;
        }
        if i < chars.len() {
            let (ch, mut style) = chars[i];
            if char_ranges.iter().any(|range| range.contains(&i)) {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            new_chars.push((ch, style));
            new_source_chars.push(source.chars.get(i).copied().flatten());
        }
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    for (ch, style) in new_chars {
        if let Some(last) = spans.last_mut()
            && last.style == style
        {
            last.content.to_mut().push(ch);
        } else {
            spans.push(Span::styled(ch.to_string(), style));
        }
    }
    line.spans = spans;
    source.chars = new_source_chars;
    source.links = new_links;
}

/// 表格单元格装饰：把单元格文本里的可打开网址后插入 ` 🌐`，用于精确计算列宽和折行。
pub(super) fn decorate_table_cell_text(cell: &str) -> String {
    if !cell.contains("http://") && !cell.contains("https://") {
        return cell.to_owned();
    }
    cell.split('\n')
        .map(decorate_plain_line_with_icons)
        .collect::<Vec<_>>()
        .join("\n")
}

fn decorate_plain_line_with_icons(line: &str) -> String {
    if !line.contains("http://") && !line.contains("https://") {
        return line.to_owned();
    }
    let found = find_http_urls(line);
    if found.is_empty() {
        return line.to_owned();
    }
    let mut output = String::with_capacity(line.len() + found.len() * 6);
    let mut cursor = 0usize;
    for item in &found {
        if !item.emit_badge {
            continue;
        }
        output.push_str(&line[cursor..item.badge_insert_byte]);
        if !output.chars().last().is_some_and(char::is_whitespace) {
            output.push(' ');
        }
        output.push(OPEN_LINK_ICON_CHAR);
        if let Some(next_ch) = line[item.badge_insert_byte..].chars().next()
            && needs_trailing_space_after_badge(next_ch)
        {
            output.push(' ');
        }
        cursor = item.badge_insert_byte;
    }
    output.push_str(&line[cursor..]);
    output
}

/// 与 `decorate_table_cell_text` 同构的字符流版本：供 `table_sources` 保持原文 provenance 与点击坐标同步。
pub(super) fn decorate_table_piece_chars(
    characters: &[(usize, char)],
) -> Vec<(Option<usize>, char, Option<String>)> {
    let plain: String = characters.iter().map(|(_, ch)| *ch).collect();
    if !plain.contains("http://") && !plain.contains("https://") {
        return characters
            .iter()
            .map(|(byte, ch)| (Some(*byte), *ch, None))
            .collect();
    }
    let found = find_http_urls(&plain);
    if found.is_empty() {
        return characters
            .iter()
            .map(|(byte, ch)| (Some(*byte), *ch, None))
            .collect();
    }
    let mut byte_to_char = vec![0usize; plain.len() + 1];
    for (char_idx, (byte_idx, ch)) in plain.char_indices().enumerate() {
        byte_to_char[byte_idx] = char_idx;
        byte_to_char[byte_idx + ch.len_utf8()] = char_idx + 1;
    }
    let badges: Vec<(usize, &str)> = found
        .iter()
        .filter(|item| item.emit_badge)
        .map(|item| (byte_to_char[item.badge_insert_byte], item.url.as_str()))
        .collect();

    let mut output: Vec<(Option<usize>, char, Option<String>)> =
        Vec::with_capacity(characters.len() + badges.len() * 3);
    let mut badge_cursor = 0usize;
    for i in 0..=characters.len() {
        while badge_cursor < badges.len() && badges[badge_cursor].0 == i {
            let url = badges[badge_cursor].1;
            if !output.last().is_some_and(|(_, ch, _)| ch.is_whitespace()) {
                output.push((None, ' ', None));
            }
            output.push((None, OPEN_LINK_ICON_CHAR, Some(url.to_owned())));
            if let Some(&(_, next_ch)) = characters.get(i)
                && needs_trailing_space_after_badge(next_ch)
            {
                output.push((None, ' ', None));
            }
            badge_cursor += 1;
        }
        if let Some(&(byte, ch)) = characters.get(i) {
            output.push((Some(byte), ch, None));
        }
    }
    output
}

/// 给表格单元格的一行文字着上链接下划线和 `🌐` 高亮色。
pub(super) fn style_table_cell_line(value: &str, base: Style) -> Vec<Span<'static>> {
    if !value.contains("http://")
        && !value.contains("https://")
        && !value.contains(OPEN_LINK_ICON_CHAR)
    {
        return vec![Span::styled(value.to_owned(), base)];
    }
    let found = find_http_urls(value);
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (byte_idx, ch) in value.char_indices() {
        let style = if ch == OPEN_LINK_ICON_CHAR {
            Style::default().fg(Color::Cyan)
        } else if found.iter().any(|item| item.range.contains(&byte_idx)) {
            base.add_modifier(Modifier::UNDERLINED)
        } else {
            base
        };
        if let Some(last) = spans.last_mut()
            && last.style == style
        {
            last.content.to_mut().push(ch);
        } else {
            spans.push(Span::styled(ch.to_string(), style));
        }
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

fn needs_trailing_space_after_badge(next: char) -> bool {
    !next.is_whitespace() && !is_closing_or_sentence_punct(next)
}

fn is_closing_or_sentence_punct(ch: char) -> bool {
    matches!(
        ch,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | ')'
            | ']'
            | '}'
            | '>'
            | '"'
            | '\''
            | '。'
            | '，'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
            | '）'
            | '】'
            | '》'
            | '」'
            | '』'
            | '·'
    )
}

/// 从任意一行文本中提取全部可打开的 HTTP(S) 网址。
/// 不依赖空格分词，因此 `博客地址是：https://83d.me`、`打开https://83d.me看看`、
/// `（https://83d.me）`、`` `https://83d.me` `` 都能准确识别。
pub(super) fn find_http_urls(line: &str) -> Vec<FoundUrl> {
    let mut results: Vec<FoundUrl> = Vec::new();
    let mut cursor = 0usize;

    while cursor < line.len() {
        let rest = &line[cursor..];
        let next_https = rest.find("https://").map(|offset| (offset, 8usize));
        let next_http = rest.find("http://").map(|offset| (offset, 7usize));
        let Some((offset, scheme_len)) = [next_https, next_http]
            .into_iter()
            .flatten()
            .min_by_key(|(offset, _)| *offset)
        else {
            break;
        };

        let start = cursor + offset;
        // 紧贴 ASCII 字母/数字/下划线/连字符的不是独立协议头（例如 `foohttps://`），
        // 但紧贴中文或全角标点（如 `博客地址是：https://83d.me`、`打开https://83d.me`）必须放行。
        if let Some(prev) = line[..start].chars().next_back()
            && (prev.is_ascii_alphanumeric() || prev == '_' || prev == '-')
        {
            cursor = start + scheme_len;
            continue;
        }

        let mut end = start + scheme_len;
        for (rel, ch) in line[end..].char_indices() {
            if !is_url_body_char(ch) {
                end += rel;
                break;
            }
            if rel + ch.len_utf8() == line[end..].len() {
                end = line.len();
            }
        }

        let trimmed_end = trim_trailing_url_punctuation(&line[start..end]) + start;
        let candidate = &line[start..trimmed_end];
        if openable_http(candidate) {
            let badge_insert_byte = badge_insert_position(line, start, trimmed_end);
            let mut emit_badge = true;
            // Markdown `[https://a.com](https://a.com)` 会渲染成 `https://a.com (https://a.com)`：
            // 保留两处下划线，但只把单个图标放在右括号之后，避免重复出现两个图标。
            if let Some(prev) = results.last_mut()
                && prev.url == candidate
                && &line[prev.range.end..start] == " ("
                && line[trimmed_end..].starts_with(')')
            {
                prev.emit_badge = false;
            }
            // 同一个位置不重复放图标
            if results
                .last()
                .is_some_and(|prev| prev.badge_insert_byte == badge_insert_byte)
            {
                emit_badge = false;
            }
            results.push(FoundUrl {
                range: start..trimmed_end,
                badge_insert_byte,
                url: candidate.to_owned(),
                emit_badge,
            });
            cursor = trimmed_end.max(start + scheme_len);
        } else {
            cursor = start + scheme_len;
        }
    }

    results
}

fn is_url_body_char(ch: char) -> bool {
    ch.is_ascii()
        && !ch.is_whitespace()
        && !ch.is_control()
        && !matches!(
            ch,
            '<' | '>' | '"' | '\'' | '`' | '{' | '}' | '|' | '^' | '\\'
        )
}

fn trim_trailing_url_punctuation(candidate: &str) -> usize {
    let mut end = candidate.len();
    while end > 0 {
        let slice = &candidate[..end];
        let Some(last) = slice.chars().next_back() else {
            break;
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') {
            end -= last.len_utf8();
            continue;
        }
        if last == ')' {
            let opens = slice.bytes().filter(|&b| b == b'(').count();
            let closes = slice.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                end -= 1;
                continue;
            }
        }
        if last == ']' {
            let opens = slice.bytes().filter(|&b| b == b'[').count();
            let closes = slice.bytes().filter(|&b| b == b']').count();
            if closes > opens {
                end -= 1;
                continue;
            }
        }
        break;
    }
    end
}

fn badge_insert_position(line: &str, start: usize, end: usize) -> usize {
    let prev = line[..start].chars().next_back();
    let next = line[end..].chars().next();
    match (prev, next) {
        (Some('('), Some(')')) => end + 1,
        (Some('（'), Some('）')) => end + '）'.len_utf8(),
        _ => end,
    }
}

pub(super) fn openable_http(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(line: &str) -> Vec<String> {
        find_http_urls(line)
            .into_iter()
            .map(|item| item.url)
            .collect()
    }

    #[test]
    fn finds_urls_after_cjk_and_fullwidth_punctuation() {
        assert_eq!(
            urls("长工阿杜: 博客地址是：https://83d.me"),
            ["https://83d.me"]
        );
        assert_eq!(urls("• 中文：https://83d.me/zh"), ["https://83d.me/zh"]);
        assert_eq!(
            urls("健康检查：https://83d.me/api/health"),
            ["https://83d.me/api/health"]
        );
        assert_eq!(urls("打开https://83d.me看看"), ["https://83d.me"]);
        assert_eq!(urls("（https://83d.me）"), ["https://83d.me"]);
        assert_eq!(urls("访问 https://83d.me。"), ["https://83d.me"]);
    }

    #[test]
    fn finds_multiple_urls_and_balanced_parentheses() {
        assert_eq!(
            urls(
                "看 https://83d.me/zh、https://83d.me/en 和 (https://en.wikipedia.org/wiki/Rust_(programming_language))!"
            ),
            [
                "https://83d.me/zh",
                "https://83d.me/en",
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
            ]
        );
    }

    #[test]
    fn rejects_credentials_but_allows_at_sign_in_path() {
        assert!(find_http_urls("https://user:secret@x.com").is_empty());
        assert!(find_http_urls("https://user@x.com").is_empty());
        assert_eq!(urls("https://x.com/@rocky"), ["https://x.com/@rocky"]);
    }

    #[test]
    fn rejects_bare_scheme_and_attached_ascii_prefix() {
        assert!(find_http_urls("https://").is_empty());
        assert!(find_http_urls("foohttps://83d.me").is_empty());
    }

    #[test]
    fn places_badge_inline_and_skips_duplicate_on_self_link() {
        let id = rendering::source::SourceId::Record(0);
        let raw = "Docs (https://example.com)";
        let mut line = Line::from(raw);
        let mut source = SourceLine::literal(id, rendering::source::SourcePart::Body, raw, 0);
        decorate_line(&mut line, &mut source);
        assert_eq!(line.to_string(), "Docs (https://example.com) 🌐");
        assert_eq!(source.links.len(), 1);
        assert_eq!(source.links[0].1, "https://example.com");

        let self_link = "https://83d.me (https://83d.me)";
        let mut line2 = Line::from(self_link);
        let mut source2 =
            SourceLine::literal(id, rendering::source::SourcePart::Body, self_link, 0);
        decorate_line(&mut line2, &mut source2);
        assert_eq!(line2.to_string(), "https://83d.me (https://83d.me) 🌐");
        assert_eq!(source2.links.len(), 1);
    }

    #[test]
    fn adds_trailing_space_only_when_followed_by_non_punctuation_text() {
        let id = rendering::source::SourceId::Record(0);
        let cases = [
            ("打开https://83d.me看看", "打开https://83d.me 🌐 看看"),
            ("访问 https://83d.me。", "访问 https://83d.me 🌐。"),
            (
                "博客 https://83d.me 你再输出",
                "博客 https://83d.me 🌐 你再输出",
            ),
            (
                "博客地址是：https://83d.me",
                "博客地址是：https://83d.me 🌐",
            ),
        ];
        for (input, expected) in cases {
            let mut line = Line::from(input);
            let mut source = SourceLine::literal(id, rendering::source::SourcePart::Body, input, 0);
            decorate_line(&mut line, &mut source);
            assert_eq!(line.to_string(), expected);
        }
    }

    #[test]
    fn open_link_icon_is_globe_occupying_two_terminal_cells() {
        assert_eq!(OPEN_LINK_ICON, "🌐");
        assert_eq!(UnicodeWidthStr::width(OPEN_LINK_ICON), 2);
    }

    fn hosted_compact_app(transcript: Vec<String>) -> App {
        let mut app = App::new(transcript, Language::ZhCn);
        app.ui.mode = crate::config::UiMode::Compact;
        app.link_open.hosted = true;
        app
    }

    fn click_left(x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn release_left(x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn find_icon_positions(terminal: &Terminal<ratatui::backend::TestBackend>) -> Vec<(u16, u16)> {
        let buffer = terminal.backend().buffer();
        let mut positions = Vec::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if buffer[(x, y)].symbol() == OPEN_LINK_ICON {
                    positions.push((x, y));
                }
            }
        }
        positions
    }

    #[test]
    fn renders_inline_globe_beside_every_url_and_clicks_open_exact_target() {
        let mut app = hosted_compact_app(vec![
            "You: 我 博客 https://83d.me 你再输出一下就行".to_owned(),
            concat!(
                "WillDeep: 博客地址是：https://83d.me\n",
                "- 中文：https://83d.me/zh\n",
                "- English：https://83d.me/en\n",
                "健康检查：`https://83d.me/api/health`\n",
                "见 [文档](https://83d.me/docs) 和 https://83d.me/about",
            )
            .to_owned(),
        ]);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        super::super::draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();

        let icons = find_icon_positions(&terminal);
        assert_eq!(icons.len(), 7, "every URL should render an inline 🌐 icon");

        // 图标应当紧跟在网址旁，而不是漂在最右侧边缘。
        for &(x, y) in &icons {
            let line: String = (0..terminal.backend().buffer().area.width)
                .map(|col| terminal.backend().buffer()[(col, y)].symbol())
                .collect();
            if line.contains("博客地址是：") {
                assert!(
                    x < 45,
                    "icon on short assistant line must sit next to URL, got x={x}: {line}"
                );
            }
        }

        let mut opened = Vec::new();
        for &(x, y) in &icons {
            let action = app.handle_link_open_mouse(click_left(x, y));
            match action {
                Some(LinkOpenAction::Open(url)) => opened.push(url),
                other => panic!("expected Open at ({x}, {y}), got {other:?}"),
            }
            // 松手事件应当被吃掉，不会误触旧选区复制。
            assert_eq!(
                app.handle_link_open_mouse(release_left(x, y)),
                Some(LinkOpenAction::Consume)
            );
        }
        assert_eq!(
            opened,
            vec![
                "https://83d.me",
                "https://83d.me",
                "https://83d.me/zh",
                "https://83d.me/en",
                "https://83d.me/api/health",
                "https://83d.me/docs",
                "https://83d.me/about",
            ]
        );
    }

    #[test]
    fn drag_copy_strips_synthetic_globe_icon() {
        let mut app = hosted_compact_app(vec![
            "WillDeep: 博客地址是：https://83d.me/zh 欢迎访问".to_owned(),
        ]);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(100, 16)).unwrap();
        super::super::draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();

        let icons = find_icon_positions(&terminal);
        assert_eq!(icons.len(), 1);
        let row = app.transcript_render_offset;
        app.chat_selection = Some(ChatSelection {
            anchor: ChatSelectionPoint { row, column: 0 },
            head: ChatSelectionPoint { row, column: 80 },
        });
        app.viewport_capture_selection();
        let copied = app.selected_chat_text();
        assert!(copied.contains("https://83d.me/zh"), "copied={copied:?}");
        assert!(
            !copied.contains(OPEN_LINK_ICON),
            "copied text must not contain globe icon: {copied:?}"
        );
    }

    #[test]
    fn wrapped_long_url_still_opens_complete_url() {
        let full_url = "https://83d.me/very/long/path/that/must/wrap/across/rows?tab=overview";
        let mut app = hosted_compact_app(vec![format!("WillDeep: 地址：{full_url}")]);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(40, 16)).unwrap();
        super::super::draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();

        let icons = find_icon_positions(&terminal);
        assert_eq!(icons.len(), 1);
        let (x, y) = icons[0];
        assert_eq!(
            app.handle_link_open_mouse(click_left(x, y)),
            Some(LinkOpenAction::Open(full_url.to_owned()))
        );
    }

    #[test]
    fn markdown_table_with_url_keeps_aligned_borders_and_clickable_globe() {
        let mut app = hosted_compact_app(vec![
            "WillDeep: | 页面 | 网址 |\n| --- | --- |\n| 博客 | https://83d.me |\n| 健康 | https://83d.me/api/health |"
                .to_owned(),
        ]);
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 20)).unwrap();
        super::super::draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();

        let table_rows: Vec<&String> = app
            .transcript_rows
            .iter()
            .filter(|row| {
                row.starts_with('┌')
                    || row.starts_with('│')
                    || row.starts_with('├')
                    || row.starts_with('└')
            })
            .collect();
        assert!(table_rows.len() >= 5);
        let expected_width = UnicodeWidthStr::width(table_rows[0].as_str());
        for row in &table_rows {
            assert_eq!(
                UnicodeWidthStr::width(row.as_str()),
                expected_width,
                "table border misaligned on row: {row}"
            );
        }

        let icons = find_icon_positions(&terminal);
        assert_eq!(icons.len(), 2);
        assert_eq!(
            app.handle_link_open_mouse(click_left(icons[0].0, icons[0].1)),
            Some(LinkOpenAction::Open("https://83d.me".to_owned()))
        );
        let _ = app.handle_link_open_mouse(release_left(icons[0].0, icons[0].1));
        assert_eq!(
            app.handle_link_open_mouse(click_left(icons[1].0, icons[1].1)),
            Some(LinkOpenAction::Open("https://83d.me/api/health".to_owned()))
        );
    }

    #[test]
    fn streaming_reply_renders_clickable_globe_immediately() {
        let mut app = hosted_compact_app(vec!["You: 给我网址".to_owned()]);
        app.stream_transient(StreamKind::Reply, "博客地址是：https://83d.me");
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 16)).unwrap();
        super::super::draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();

        let icons = find_icon_positions(&terminal);
        assert_eq!(icons.len(), 1);
        assert_eq!(
            app.handle_link_open_mouse(click_left(icons[0].0, icons[0].1)),
            Some(LinkOpenAction::Open("https://83d.me".to_owned()))
        );
    }

    #[test]
    fn non_hosted_terminal_omits_globe_icon() {
        let mut app = App::new(
            vec!["WillDeep: 博客地址是：https://83d.me".to_owned()],
            Language::ZhCn,
        );
        app.ui.mode = crate::config::UiMode::Compact;
        app.link_open.hosted = false;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(80, 16)).unwrap();
        super::super::draw(
            &mut terminal,
            &mut app,
            &SkillCatalog::default(),
            &quiet_test_session(),
        )
        .unwrap();

        assert!(find_icon_positions(&terminal).is_empty());
        assert!(app.link_open.badges.is_empty());
    }
}
