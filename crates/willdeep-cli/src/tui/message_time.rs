//! Display-only message times. Old Runtime processes need no schema changes.
use super::narration::FoldedTranscript;
use super::rendering::source::{self, SourceFrame, SourceId, SourcePart, SourceRow};
use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

pub(super) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn relative_time(sent: u64, current: u64, language: Language) -> String {
    let age = current.saturating_sub(sent);
    if age < MINUTE {
        return language.text("刚刚", "now", "たった今").to_owned();
    }
    let (count, unit) = if age < HOUR {
        (age / MINUTE, language.text("分前", "m ago", "分前"))
    } else if age < DAY {
        (age / HOUR, language.text("小时前", "h ago", "時間前"))
    } else {
        (age / DAY, language.text("天前", "d ago", "日前"))
    };
    format!("{count}{unit}")
}

/// 消息行尾的标注：相对时间后面跟这条消息落进记录时记下的模型名。
/// 没有记下模型名时只留时间，不拿会话当前的模型去猜。
fn message_label(time: String, model: Option<&str>) -> String {
    match model.map(str::trim).filter(|model| !model.is_empty()) {
        Some(model) => format!("{time} · {model}"),
        None => time,
    }
}

/// 用户或助手说的话。系统行、工具行、分隔线都不算：它们不记时间，也不算
/// 「又聊了几句」。
pub(super) fn is_message(row: &str) -> bool {
    row.starts_with("You: ") || row.starts_with(ASSISTANT_ROW_PREFIX)
}

fn key(row: &str) -> String {
    format!("{:x}", Sha256::digest(row.as_bytes()))
}

#[derive(Default)]
pub(super) struct MessageTimes {
    rows: Vec<Option<u64>>,
    // Hashes and duplicate ordinals, never message bodies or model context.
    known: HashMap<String, Vec<Option<u64>>>,
    path: Option<PathBuf>,
    dirty: bool,
    offsets: HashMap<String, usize>,
    pub(super) event_time: Option<u64>,
}

impl MessageTimes {
    pub(super) fn reserve_delivery(
        &mut self,
        transcript: &[String],
        text: &str,
        pending_copies: usize,
        sent_at: u64,
    ) {
        let row = terminal_safe_text(&format!("You: {text}"));
        let digest = key(&row);
        let ordinal = transcript
            .iter()
            .filter(|previous| **previous == row)
            .count()
            + pending_copies
            + self.offsets.get(&digest).copied().unwrap_or_default();
        let times = self.known.entry(digest).or_default();
        times.resize(times.len().max(ordinal + 1), None);
        times[ordinal] = Some(sent_at);
        self.dirty = true;
    }
    pub(super) fn recording_time(&self) -> u64 {
        self.event_time
            .filter(|value| *value > 0)
            .unwrap_or_else(now)
    }
    fn load(&mut self, path: PathBuf, transcript: &[String]) -> Result<()> {
        let previous_error = self.flush().err();
        self.rows.clear();
        self.known.clear();
        self.offsets.clear();
        self.dirty = false;
        self.path = Some(path.clone());
        self.known = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("read TUI message times")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => return Err(error).context("read TUI message times"),
        };
        let mut ordinals = HashMap::<String, usize>::new();
        self.rows = transcript
            .iter()
            .map(|row| {
                if !is_message(row) {
                    return None;
                }
                let digest = key(row);
                let ordinal = ordinals.entry(digest.clone()).or_default();
                let time = self
                    .known
                    .get(&digest)
                    .and_then(|times| times.get(*ordinal))
                    .copied()
                    .flatten();
                *ordinal += 1;
                time
            })
            .collect();
        if let Some(error) = previous_error {
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn observe(&mut self, transcript: &[String], current: u64) {
        self.rows.resize(transcript.len(), None);
        let Some((last, previous)) = transcript.split_last() else {
            return;
        };
        if !is_message(last) {
            return;
        }
        let digest = key(last);
        let ordinal = previous.iter().filter(|row| *row == last).count()
            + self.offsets.get(&digest).copied().unwrap_or_default();
        let times = self.known.entry(digest).or_default();
        times.resize(times.len().max(ordinal + 1), None);
        times[ordinal] = Some(current);
        self.rows[previous.len()] = Some(current);
        self.dirty = true;
    }

    pub(super) fn remove(&mut self, index: usize) {
        if index < self.rows.len() {
            self.rows.remove(index);
        }
    }

    /// Reorder only the live projection; historical duplicate ordinals stay put.
    pub(super) fn move_row_to_end(&mut self, index: usize, row_count: usize) {
        if index >= row_count {
            return;
        }
        self.rows.resize(row_count, None);
        self.rows[index..].rotate_left(1);
    }

    /// Transfer a receipt's original time, including an unknown time, without
    /// rewriting the historical hash/ordinal ledger or inventing a timestamp.
    pub(super) fn copy_time(&mut self, from: usize, to: usize) {
        let time = self.time_at(from);
        self.rows.resize(self.rows.len().max(to + 1), None);
        self.rows[to] = time;
    }

    pub(super) fn clear_rows(&mut self, transcript: &[String]) {
        for row in transcript.iter().filter(|row| is_message(row)) {
            *self.offsets.entry(key(row)).or_default() += 1;
        }
        self.rows.clear();
    }

    pub(super) fn time_at(&self, index: usize) -> Option<u64> {
        self.rows.get(index).copied().flatten()
    }

    pub(super) fn labels(
        &self,
        count: usize,
        language: Language,
        current: u64,
    ) -> Vec<Option<String>> {
        (0..count)
            .map(|index| {
                self.rows
                    .get(index)
                    .copied()
                    .flatten()
                    .map(|sent| relative_time(sent, current, language))
            })
            .collect()
    }

    fn flush(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        std::fs::create_dir_all(path.parent().expect("message time directory"))?;
        let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec(&self.known)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        drop(file);
        if let Err(error) = std::fs::rename(&temporary, path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(error).context("save TUI message times");
        }
        self.dirty = false;
        Ok(())
    }
}

impl App {
    pub(super) fn reload_message_times(&mut self, id: uuid::Uuid) {
        let Some(path) = self
            .message_times
            .path
            .as_ref()
            .map(|path| path.with_file_name(format!("{id}.json")))
        else {
            return;
        };
        if let Err(error) = self.message_times.load(path, &self.transcript) {
            self.message_time_error(error);
        }
    }
    pub(super) fn load_message_times(&mut self, home: &Path, id: uuid::Uuid) {
        let path = home.join("tui-message-times").join(format!("{id}.json"));
        if let Err(error) = self.message_times.load(path, &self.transcript) {
            self.message_time_error(error);
        }
    }

    pub(super) fn save_message_times(&mut self) {
        if let Err(error) = self.message_times.flush() {
            self.message_time_error(error);
        }
    }

    pub(super) fn append_transcript_at(&mut self, row: String, sent_at: u64) {
        self.append_transcript(row);
        self.message_times.observe(&self.transcript, sent_at);
        self.refresh_transcript_height();
    }

    pub(super) fn timed_transcript_height(&self) -> usize {
        let folded = self.display_transcript();
        let labels = self.message_time_labels(&folded, now());
        self.render_user_transcript(&folded, &labels, None, folded.rows.len())
            .text
            .lines
            .len()
    }

    fn message_time_error(&mut self, error: anyhow::Error) {
        self.notice = Some(format!(
            "{}: {error:#}",
            self.language.text(
                "消息时间保存或读取失败",
                "Could not save or read message times",
                "メッセージ時刻の保存・読込に失敗しました"
            )
        ));
    }

    pub(super) fn message_time_labels(
        &self,
        folded: &FoldedTranscript,
        current: u64,
    ) -> Vec<Option<String>> {
        let mut labels = vec![None; folded.rows.len()];
        // 折叠视图只覆盖渲染区：跳过归档掉的前缀，归档区有说明行时整体右移一格。
        let floor = self.archive_floor.min(self.transcript.len());
        let shift = usize::from(floor > 0);
        for (index, row) in self.transcript.iter().enumerate().skip(floor) {
            if is_message(row)
                && let Some(Some(sent)) = self.message_times.rows.get(index)
                && let Some(target) = folded
                    .index_of
                    .get(index - floor + shift)
                    .and_then(|index| labels.get_mut(*index))
            {
                *target = Some(message_label(
                    relative_time(*sent, current, self.language),
                    row.starts_with(ASSISTANT_ROW_PREFIX)
                        .then(|| self.transcript_models.get(index).and_then(Option::as_deref))
                        .flatten(),
                ));
            }
        }
        labels
    }
}

#[cfg(test)]
pub(super) fn render_with_times(
    rows: &[String],
    labels: &[Option<String>],
    search: Option<&str>,
    width: usize,
    language: Language,
) -> Text<'static> {
    render_with_user_folds(
        rows,
        labels,
        search,
        width,
        language,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &[],
    )
    .text
}

/// 一帧聊天区：画好的文字、用户消息的「显示更多」位置、工具行的点击位置。
/// 工具点击位置是（样式行号，记录位置，是不是「收起」那一行）。
pub(super) struct FoldedFrame {
    pub(super) text: Text<'static>,
    pub(super) sources: SourceFrame,
    /// 与显示行对齐，用户行只允许复制此范围，其他行没有额外边界。
    pub(super) selection_bounds: Vec<Option<std::ops::Range<usize>>>,
    pub(super) user_controls: Vec<(usize, usize)>,
    pub(super) tool_controls: Vec<(usize, usize, bool)>,
    /// 附件标签所在的样式行：行号、记录位置、附件序号（从 0 起）。
    pub(super) attachment_hits: Vec<(usize, usize, usize)>,
    /// 代码块范围，行号相对 `text`。复制和徽标都按它落点。
    pub(super) code_blocks: Vec<rendering::CodeBlockLines>,
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn render_with_user_folds(
    rows: &[String],
    labels: &[Option<String>],
    search: Option<&str>,
    width: usize,
    language: Language,
    users: &BTreeMap<usize, (usize, bool)>,
    tools: &BTreeMap<usize, (usize, Option<String>, bool)>,
    attachments: &[Vec<MessageAttachment>],
) -> FoldedFrame {
    render_transcript(
        rows,
        labels,
        search,
        width,
        language,
        users,
        tools,
        attachments,
        "",
        0,
        &BTreeSet::new(),
    )
}

/// [`render_with_user_folds`] 加上两样只影响画面的设置：回复行显示的名字，
/// 以及每条记录之间额外空出的行数。记录原文不动，显示名由调用方明确指定。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_transcript(
    rows: &[String],
    labels: &[Option<String>],
    search: Option<&str>,
    width: usize,
    language: Language,
    users: &BTreeMap<usize, (usize, bool)>,
    tools: &BTreeMap<usize, (usize, Option<String>, bool)>,
    attachments: &[Vec<MessageAttachment>],
    assistant_name: &str,
    spacing: u8,
    queued_users: &BTreeSet<usize>,
) -> FoldedFrame {
    render_transcript_with_links(
        rows,
        labels,
        search,
        width,
        language,
        users,
        tools,
        attachments,
        assistant_name,
        spacing,
        queued_users,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_transcript_with_links(
    rows: &[String],
    labels: &[Option<String>],
    search: Option<&str>,
    width: usize,
    language: Language,
    users: &BTreeMap<usize, (usize, bool)>,
    tools: &BTreeMap<usize, (usize, Option<String>, bool)>,
    attachments: &[Vec<MessageAttachment>],
    assistant_name: &str,
    spacing: u8,
    queued_users: &BTreeSet<usize>,
    link_badges: bool,
) -> FoldedFrame {
    let last = rows.len().saturating_sub(1);
    let mut text = Text::default();
    let mut selection_bounds = Vec::new();
    let mut controls = Vec::new();
    let mut tool_controls = Vec::new();
    let mut attachment_hits = Vec::new();
    let mut code_blocks = Vec::new();
    let mut sources = SourceFrame::default();
    for (index, row) in rows.iter().enumerate() {
        let id = SourceId::Record(index);
        sources
            .parts
            .insert((id, SourcePart::Body), source::record_body(row).to_owned());
        // 这里按行画，调用方可能只传入到某个命中为止的切片，所以「轮到你」只在
        // 真正画整段聊天区的最后一行时才补上。
        // 单行渲染自己不补「轮到你」：那是整段聊天区最后一行的事，这里补了一次，
        // 里面再补一次就会叠成两句。
        let displayed = divider_without_your_turn(row, language);
        let is_user = displayed.starts_with("You: ");
        let entry_width = if is_user {
            user_message::content_width(width)
        } else {
            width
        };
        // 用户只画正文；角色判断先于移除前缀，正文里的角色文本不再被解释。
        // 助手走带代码块标注的 Markdown 路径；名字只影响画面，不修改记录。
        let (mut entry, mut row_code_blocks, mut entry_sources) = if is_user {
            let (text, mapped) = user_message::render_body(
                &displayed,
                search,
                entry_width,
                id,
                queued_users.contains(&index),
                link_badges,
            );
            (text, Vec::new(), mapped)
        } else if let Some(body) = displayed.strip_prefix(ASSISTANT_ROW_PREFIX) {
            source::assistant_entry(body, search, width, assistant_name, id, link_badges)
        } else {
            let mut text = rendering::colored_transcript_entry_with_name(
                &displayed,
                search,
                entry_width,
                language,
                assistant_name,
            );
            let mut mappings = source::ordinary_lines(id, &displayed, &text);
            if link_badges {
                link_open::decorate_text(&mut text, &mut mappings);
            }
            let (text, mapped) = rendering::wrap_styled_text_sourced(text, entry_width, &mappings);
            (text, Vec::new(), mapped)
        };
        // 附件接在这句话下面：标签行可点，文本附件把正文也摊出来（超长一起折叠）。
        let user = users.get(&index).copied();
        if let Some((source, _)) = user
            && let Some(list) = attachments.get(source)
        {
            for (attachment_index, attachment) in list.iter().enumerate() {
                let (lines, label_lines, mapped) = attachment_lines(
                    attachment,
                    attachment_index,
                    language,
                    entry_width,
                    id,
                    &mut sources,
                );
                entry_sources.extend(mapped);
                let label_at = text.lines.len() + entry.lines.len();
                for offset in 0..label_lines {
                    attachment_hits.push((label_at + offset, source, attachment_index));
                }
                entry.lines.extend(lines);
            }
        }
        if let Some((source, expanded)) = user
            && entry.lines.len() > user_message::PREVIEW_LINES
        {
            if !expanded {
                entry.lines.truncate(user_message::PREVIEW_LINES);
                entry_sources.truncate(user_message::PREVIEW_LINES);
                // 折掉的那部分里的附件标签看不见，也就点不了。
                let visible_until = text.lines.len() + user_message::PREVIEW_LINES;
                attachment_hits.retain(|(line, _, _)| *line < visible_until);
            }
            let label = if expanded {
                language.text("− 收起", "− Show less", "− 折りたたむ")
            } else {
                language.text("… 显示更多", "… Show more", "… もっと見る")
            };
            let control = wrap_styled_text(
                Text::from(Line::styled(
                    label.to_owned(),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
                entry_width,
            );
            controls.extend(
                (0..control.lines.len())
                    .map(|line| (text.lines.len() + entry.lines.len() + line, source)),
            );
            entry_sources.extend(
                (0..control.lines.len()).map(|_| SourceRow::empty(id, SourcePart::Control, 0)),
            );
            entry.lines.extend(control.lines);
        }
        // 工具行整行可点。点开后完整命令接在它下面，再跟一行「收起」，那一行单独可点。
        if let Some((source, expansion, diff)) = tools.get(&index) {
            let source = *source;
            tool_controls.extend(
                (0..entry.lines.len()).map(|line| (text.lines.len() + line, source, false)),
            );
            if let Some(detail) = expansion {
                sources
                    .parts
                    .insert((id, SourcePart::ToolDetail), detail.clone());
                let detail_rendered = tool_visuals::detail_lines(detail, *diff);
                let (detail_text, detail_sources) = source::wrap_literal(
                    detail_rendered,
                    id,
                    SourcePart::ToolDetail,
                    detail,
                    width,
                );
                entry.lines.extend(detail_text.lines);
                entry_sources.extend(detail_sources);
                let collapse = wrap_styled_text(
                    Text::from(Line::styled(
                        narration::tool_collapse_label(language).to_owned(),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )),
                    width,
                );
                tool_controls.extend(
                    (0..collapse.lines.len())
                        .map(|line| (text.lines.len() + entry.lines.len() + line, source, true)),
                );
                entry_sources.extend(
                    (0..collapse.lines.len()).map(|_| SourceRow::empty(id, SourcePart::Control, 0)),
                );
                entry.lines.extend(collapse.lines);
            }
        }
        if let Some(Some(label)) = labels.get(index) {
            let suffix = if is_user && UnicodeWidthStr::width(label.as_str()) + 3 > entry_width {
                label.clone()
            } else {
                format!(" · {label}")
            };
            let suffix_width = UnicodeWidthStr::width(suffix.as_str());
            if suffix_width <= entry_width
                && let Some(last) = entry.lines.iter().rposition(|line| line.width() > 0)
            {
                let span = Span::styled(
                    suffix,
                    Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
                );
                if entry.lines[last].width() + suffix_width <= entry_width
                    && span.content.starts_with(" · ")
                {
                    entry.lines[last].spans.push(span);
                } else {
                    // 时间标签另起一行时插在块内还是块后：块内的行号要跟着 +1，
                    // 否则双击范围会少最后一行、徽标也会错位。
                    let at = last + 1;
                    entry.lines.insert(at, Line::from(span));
                    entry_sources.insert(at, SourceRow::empty(id, SourcePart::Time, 0));
                    for block in &mut row_code_blocks {
                        if block.start >= at {
                            block.start += 1;
                            block.end += 1;
                        } else if block.end > at {
                            block.end += 1;
                        }
                    }
                }
            }
        }
        // 放在时间标签之后：时间标签按原行宽决定贴在行尾还是另起一行，
        // 「轮到你」不能先把行撑宽，否则窄屏上时间会被挤到下一行。
        if index == last && displayed.starts_with(TURN_DIVIDER_PREFIX) {
            let label = format!(" · {}", your_turn_label(language));
            if let Some(line) = entry.lines.iter_mut().rev().find(|line| line.width() > 0) {
                line.push_span(Span::raw(label));
            }
        }
        if is_user && queued_users.contains(&index) {
            let hint = wrap_styled_text(
                Text::from(Line::styled(
                    user_message::queue_hint(language),
                    Style::default().fg(Color::Gray).add_modifier(Modifier::DIM),
                )),
                entry_width,
            );
            entry_sources.extend(
                (0..hint.lines.len()).map(|_| SourceRow::empty(id, SourcePart::Decoration, 0)),
            );
            entry.lines.extend(hint.lines);
        }
        selection_bounds.resize(text.lines.len(), None);
        if is_user {
            let bounds = user_message::style_block(&mut entry, width);
            for (mapped, bound) in entry_sources.iter_mut().zip(&bounds) {
                mapped.shift_columns(bound.start);
            }
            selection_bounds.extend(bounds.into_iter().map(Some));
        } else {
            selection_bounds.resize(text.lines.len() + entry.lines.len(), None);
        }
        let block_base = text.lines.len();
        code_blocks.extend(
            row_code_blocks
                .into_iter()
                .map(|block| rendering::CodeBlockLines {
                    start: block_base + block.start,
                    end: block_base + block.end,
                    content: block.content,
                }),
        );
        debug_assert_eq!(entry_sources.len(), entry.lines.len());
        sources.rows.extend(entry_sources);
        text.lines.extend(entry.lines);
        // 分隔线属于上一轮输出，基础间距和额外行距都不将它与回答拆开。
        // 用户消息前后、连续回复之间仍留空行；最后一条记录后不留空行。
        let next = rows.get(index + 1);
        let followed_by_user = next.is_some_and(|row| row.starts_with("You:"));
        let followed_by_reply = displayed.starts_with(ASSISTANT_ROW_PREFIX)
            && next.is_some_and(|row| row.starts_with(ASSISTANT_ROW_PREFIX));
        let blanks = if next.is_some_and(|row| row.starts_with(TURN_DIVIDER_PREFIX)) {
            0
        } else {
            usize::from(
                (followed_by_user && !displayed.is_empty())
                    || (is_user && next.is_some_and(|row| !row.is_empty()))
                    || followed_by_reply,
            )
            .saturating_add(usize::from(spacing))
        };
        if blanks > 0 && index != last {
            let grown = text.lines.len() + blanks;
            text.lines.resize_with(grown, Line::default);
            sources
                .rows
                .resize_with(grown, || SourceRow::empty(id, SourcePart::Decoration, 0));
        }
    }
    selection_bounds.resize(text.lines.len(), None);
    FoldedFrame {
        text,
        sources,
        selection_bounds,
        user_controls: controls,
        tool_controls,
        attachment_hits,
        code_blocks,
    }
}

/// 一个附件画出来的行，以及其中属于可点标签的行数（标签在最前）。
fn attachment_lines(
    attachment: &MessageAttachment,
    index: usize,
    language: Language,
    width: usize,
    id: SourceId,
    sources: &mut SourceFrame,
) -> (Vec<Line<'static>>, usize, Vec<SourceRow>) {
    let number = index + 1;
    let (name, dimensions, body) = match attachment {
        MessageAttachment::Text { name, content } => (name.clone(), None, Some(content.clone())),
        MessageAttachment::Image {
            name,
            width,
            height,
            ..
        } => (name.clone(), Some((*width, *height)), None),
    };
    let mut label = format!(
        "{} {number} · {name}",
        language.text("附件", "Attachment", "添付")
    );
    if let Some((width, height)) = dimensions {
        label.push_str(&format!(" · {width}×{height}"));
    }
    sources
        .parts
        .insert((id, SourcePart::AttachmentLabel(index)), label.clone());
    let label_text = Text::from(Line::styled(
        label.clone(),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    let (label_text, mut mapped) = source::wrap_literal(
        label_text,
        id,
        SourcePart::AttachmentLabel(index),
        &label,
        width,
    );
    let label_lines = label_text.lines.len();
    let mut lines = label_text.lines;
    if let Some(content) = body {
        let content = terminal_safe_text(&content);
        sources
            .parts
            .insert((id, SourcePart::AttachmentBody(index)), content.clone());
        let text = Text::from(
            content
                .split('\n')
                .map(|line| Line::styled(line.to_owned(), Style::default().fg(Color::DarkGray)))
                .collect::<Vec<_>>(),
        );
        let (text, body_sources) =
            source::wrap_literal(text, id, SourcePart::AttachmentBody(index), &content, width);
        lines.extend(text.lines);
        mapped.extend(body_sources);
    }
    (lines, label_lines, mapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_times_cover_boundaries_languages_and_clock_skew() {
        for (age, zh, en, ja) in [
            (0, "刚刚", "now", "たった今"),
            (59, "刚刚", "now", "たった今"),
            (60, "1分前", "1m ago", "1分前"),
            (3600, "1小时前", "1h ago", "1時間前"),
            (3 * DAY, "3天前", "3d ago", "3日前"),
        ] {
            for (language, expected) in
                [(Language::ZhCn, zh), (Language::En, en), (Language::Ja, ja)]
            {
                assert_eq!(relative_time(100, 100 + age, language), expected);
            }
        }
        assert_eq!(relative_time(200, 100, Language::En), "now");
    }

    #[test]
    fn times_survive_reopening_without_inventing_history_or_losing_duplicates() {
        let root = std::env::temp_dir().join(format!("tui-times-{}", uuid::Uuid::new_v4()));
        let path = root.join("times.json");
        let mut times = MessageTimes::default();
        let mut rows = vec!["You: legacy".to_owned()];
        times.load(path.clone(), &rows).unwrap();
        assert_eq!(times.rows, [None]);
        rows.push("You: again".into());
        times.observe(&rows, 100);
        rows.push("You: again".into());
        times.observe(&rows, 200);
        times.flush().unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("again"));
        times.load(path, &rows).unwrap();
        assert_eq!(times.rows, [None, Some(100), Some(200)]);
        times.remove(1);
        assert_eq!(times.rows, [None, Some(200)]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn moving_and_copying_rows_leave_the_historical_time_ledger_unchanged() {
        let mut times = MessageTimes::default();
        let mut rows = vec!["You: duplicate".to_owned()];
        times.observe(&rows, 100);
        rows.push("You: duplicate".into());
        times.observe(&rows, 200);
        let known = times.known.clone();
        let offsets = times.offsets.clone();
        times.dirty = false;
        times.event_time = Some(300);

        times.move_row_to_end(0, 4);
        assert_eq!(times.rows, [Some(200), None, None, Some(100)]);
        times.copy_time(3, 1);
        assert_eq!(times.rows, [Some(200), Some(100), None, Some(100)]);
        times.copy_time(2, 0);
        assert_eq!(times.rows, [None, Some(100), None, Some(100)]);
        times.copy_time(50, 3);
        assert_eq!(times.time_at(3), None);
        times.copy_time(1, 5);
        assert_eq!(times.rows, [None, Some(100), None, None, None, Some(100)]);
        times.move_row_to_end(6, 6);
        assert_eq!(times.time_at(5), Some(100));
        assert_eq!(times.known, known);
        assert_eq!(times.offsets, offsets);
        assert_eq!(times.event_time, Some(300));
        assert!(!times.dirty);
    }

    #[test]
    fn timestamps_do_not_change_markdown_tables_code_or_overflow_narrow_windows() {
        for body in [
            "You: 中文",
            "WillDeep: ```rust\nlet x = 1;\n```",
            "WillDeep: | A | B |\n|---|---|\n| 1 | 2 |",
        ] {
            for width in [8, 30, 80] {
                let rendered = render_with_times(
                    &[body.into()],
                    &[Some("1分前".into())],
                    None,
                    width,
                    Language::ZhCn,
                );
                assert!(rendered.lines.iter().all(|line| line.width() <= width));
                assert!(
                    text_rows(&rendered)
                        .iter()
                        .any(|line| line.contains("1分前"))
                );
            }
        }
    }

    #[test]
    fn clearing_the_view_does_not_overwrite_an_older_identical_message_time() {
        let mut times = MessageTimes::default();
        let mut rows = vec!["You: again".to_owned()];
        times.observe(&rows, 100);
        times.clear_rows(&rows);
        rows.clear();
        rows.push("You: again".into());
        times.observe(&rows, 200);
        assert_eq!(times.known[&key("You: again")], [Some(100), Some(200)]);
    }

    #[test]
    fn queued_delivery_and_model_read_preserve_the_original_message_time() {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.input.insert("status?");
        app.queue_submitted_prompt();
        app.message_times.observe(&app.transcript, 100);
        app.note_steering_delivered("status?", app.queued_submission_time(0));
        app.remove_queued_prompt_row(0);
        app.queued_prompts.pop_front();
        app.note_model_step_started();
        assert_eq!(app.transcript, ["You: status?"]);
        assert_eq!(app.message_times.time_at(0), Some(100));
        let folded = app.display_transcript();
        assert_eq!(
            app.message_time_labels(&folded, 160),
            [Some("1分前".into())]
        );
        // 旧用户行即使存过模型也只显示发送时间；当前模型同样不参与用户标签。
        app.transcript_models[0] = Some("glm-5".into());
        app.display_model = Some("qwen".into());
        assert_eq!(
            app.message_time_labels(&folded, 160),
            [Some("1分前".into())]
        );
        app.transcript_models[0] = Some("  ".into());
        assert_eq!(
            app.message_time_labels(&folded, 160),
            [Some("1分前".into())]
        );
    }

    #[test]
    fn each_row_keeps_the_model_recorded_when_it_landed() {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.display_model = Some("glm-5".into());
        app.append_transcript("You: 第一句".into());
        app.reply_model = Some("glm-5".into());
        app.append_transcript("WillDeep: glm 的回答".into());
        // 中途换成另一个模型：已经落下去的行不动，之后的行盖新的。
        app.display_model = Some("Qwen3.8-27B".into());
        app.reply_model = Some("Qwen3.8-27B".into());
        app.append_transcript("You: 第二句".into());
        app.append_transcript("WillDeep: qwen 的回答".into());
        // 工具行、系统行不是模型的原话，不盖章。
        app.append_transcript("· ✓ read_file · src/main.rs".into());
        app.append_transcript("System: 已切换".into());
        assert_eq!(
            app.transcript_models,
            vec![
                None,
                Some("glm-5".into()),
                None,
                Some("Qwen3.8-27B".into()),
                None,
                None,
            ]
        );
        let folded = app.display_transcript();
        let labels = app.message_time_labels(&folded, now());
        assert_eq!(
            labels.iter().flatten().collect::<Vec<_>>(),
            vec![
                &"刚刚".to_owned(),
                &"刚刚 · glm-5".to_owned(),
                &"刚刚".to_owned(),
                &"刚刚 · Qwen3.8-27B".to_owned(),
            ]
        );
    }

    #[test]
    fn age_labels_refresh_while_the_cached_message_source_stays_unchanged() {
        let mut app = App::new(Vec::new(), Language::En);
        app.append_transcript_at("You: still here".into(), now());
        app.prepare_transcript_frame();
        assert!(app.transcript_rows.iter().any(|row| row.contains("now")));
        app.message_times
            .observe(&app.transcript, now().saturating_sub(3 * DAY));
        app.prepare_transcript_frame();
        assert!(app.transcript_rows.iter().any(|row| row.contains("3d ago")));
        assert_eq!(app.transcript, ["You: still here"]);
    }

    #[test]
    fn replayed_runtime_message_uses_event_time_and_does_not_backdate_new_input() {
        let root = std::env::temp_dir().join(format!("tui-event-times-{}", uuid::Uuid::new_v4()));
        let store = SessionStore::new(&root);
        let mut session = Session::new(root.clone(), None, "message times");
        session.runtime_managed = true;
        let mut app = App::new(Vec::new(), Language::En);
        app.begin_turn(true, "replaying".into());
        app.response_style = Some(willdeep_core::ResponseStyle::Detailed);
        runtime_ui::apply_runtime_events(
            &mut app,
            vec![crate::daemon::RemoteRuntimeEvent {
                sequence: 1,
                timestamp: 100,
                kind: "task.output".into(),
                message: "task_id=test {\"type\":\"assistant_text\",\"text\":\"earlier reply\"}"
                    .into(),
                visible: true,
                session_id: Some(session.id),
            }],
            &mut session,
            &store,
        )
        .unwrap();
        assert_eq!(app.message_times.time_at(0), Some(100));
        assert_eq!(app.message_times.event_time, None);
        app.append_transcript("You: new input".into());
        assert!(app.message_times.time_at(1).unwrap() > 100);
    }

    #[test]
    fn selected_duplicate_keeps_its_time_even_if_tui_reopens_before_model_read() {
        let root =
            std::env::temp_dir().join(format!("tui-delivery-times-{}", uuid::Uuid::new_v4()));
        let id = uuid::Uuid::new_v4();
        let mut app = App::new(Vec::new(), Language::En);
        app.load_message_times(&root, id);
        for sent_at in [100, 200] {
            app.input.insert("again");
            app.queue_submitted_prompt();
            app.message_times.observe(&app.transcript, sent_at);
        }
        assert_eq!(app.queued_submission_time(1), 200);
        app.note_steering_delivered("again", app.queued_submission_time(1));
        app.remove_queued_prompt_row(1);
        app.queued_prompts.remove(1);
        app.message_times.flush().unwrap();
        let mut reopened = App::new(vec!["You: again".into()], Language::En);
        reopened.load_message_times(&root, id);
        assert_eq!(reopened.message_times.time_at(0), Some(200));
        app.note_model_step_started();
        assert_eq!(app.message_times.time_at(0), Some(100));
        assert_eq!(app.message_times.time_at(1), Some(200));
        std::fs::remove_dir_all(root).unwrap();
    }
}
