use super::*;
use crate::daemon::RemoteRuntimeEvent;
use std::path::Path;
use willdeep_core::provider::ProviderEvent;

// Always return control to the input selector between bounded bursts. A single
// large event remains atomic, including a tool result or an approval request.
const EVENTS_PER_FRAME: usize = 64;
const BYTES_PER_FRAME: usize = 64 * 1024;

pub(super) struct RuntimeEvents {
    rx: mpsc::UnboundedReceiver<Vec<RemoteRuntimeEvent>>,
    pending: VecDeque<RemoteRuntimeEvent>,
}

impl RuntimeEvents {
    pub(super) fn channel() -> (mpsc::UnboundedSender<Vec<RemoteRuntimeEvent>>, Self) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            tx,
            Self {
                rx,
                pending: VecDeque::new(),
            },
        )
    }

    /// Replace the channel, not just the buffer. A retiring follower can
    /// otherwise send its last packet after the workspace switch.
    pub(super) fn reconnect(&mut self) -> mpsc::UnboundedSender<Vec<RemoteRuntimeEvent>> {
        let (tx, fresh) = Self::channel();
        *self = fresh;
        tx
    }

    pub(super) async fn recv(&mut self) -> Option<Vec<RemoteRuntimeEvent>> {
        if self.pending.is_empty() {
            let mut events = self.rx.recv().await?;
            for _ in 1..EVENTS_PER_FRAME {
                if events.len() >= EVENTS_PER_FRAME {
                    break;
                }
                let Ok(mut next) = self.rx.try_recv() else {
                    break;
                };
                events.append(&mut next);
            }
            // Cursor advancement discards lower sequences. Sort an entire
            // replay packet before splitting it across several frames.
            events.sort_by_key(|event| event.sequence);
            self.pending = events.into();
        }
        let mut bytes = 0usize;
        let mut count = 0;
        for event in self.pending.iter().take(EVENTS_PER_FRAME) {
            bytes = bytes.saturating_add(event.message.len());
            if count > 0 && bytes > BYTES_PER_FRAME {
                break;
            }
            count += 1;
        }
        Some(self.pending.drain(..count).collect())
    }
}

fn delta(message: &mut UiMessage) -> Option<(StreamKind, &mut String)> {
    match message {
        UiMessage::Agent(AgentEvent::ProviderProgress(ProviderEvent::TextDelta(text))) => {
            Some((StreamKind::Reply, text))
        }
        UiMessage::Agent(AgentEvent::ProviderProgress(ProviderEvent::ReasoningDelta(text))) => {
            Some((StreamKind::Reasoning, text))
        }
        _ => None,
    }
}

/// Coalesce already queued local tokens, never waiting for more. Store a
/// different message for the next frame so a gate cannot be swallowed by a
/// stream or reordered relative to the next provider event.
pub(super) async fn next_local(
    rx: &mut mpsc::UnboundedReceiver<UiMessage>,
    deferred: &mut Option<UiMessage>,
) -> Option<UiMessage> {
    let mut message = match deferred.take() {
        Some(message) => message,
        None => rx.recv().await?,
    };
    if let Some((kind, text)) = delta(&mut message) {
        for _ in 1..EVENTS_PER_FRAME {
            if text.len() >= BYTES_PER_FRAME {
                break;
            }
            let Ok(mut next) = rx.try_recv() else { break };
            if let Some((next_kind, part)) = delta(&mut next)
                && next_kind == kind
                && text.len().saturating_add(part.len()) <= BYTES_PER_FRAME
            {
                text.push_str(part);
            } else {
                *deferred = Some(next);
                break;
            }
        }
    }
    Some(message)
}

/// One Git scan per workspace in flight, plus one dirty bit for an arbitrary
/// number of completed commands while it runs.
#[derive(Default)]
pub(super) struct GitRefresh(BTreeMap<PathBuf, bool>);

impl GitRefresh {
    pub(super) fn begin(&mut self, workspace: &Path) -> bool {
        if let Some(dirty) = self.0.get_mut(workspace) {
            *dirty = true;
            return false;
        }
        self.0.insert(workspace.to_owned(), false);
        true
    }

    pub(super) fn finish(&mut self, workspace: &Path) -> bool {
        self.0.remove(workspace).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(sequence: u64) -> RemoteRuntimeEvent {
        RemoteRuntimeEvent {
            sequence,
            timestamp: 0,
            kind: "task.output".to_owned(),
            message: "preview".to_owned(),
            visible: true,
            session_id: None,
        }
    }

    #[tokio::test]
    async fn replay_gives_input_a_chance_between_frames_without_advancing_past_older_events() {
        let (tx, mut events) = RuntimeEvents::channel();
        let total = 4_097;
        assert!(tx.send((1..=total).rev().map(event).collect()).is_ok());
        drop(tx);
        let mut sequences = Vec::new();
        let mut frames = 0;
        while let Some(packet) = events.recv().await {
            assert!(packet.len() <= EVENTS_PER_FRAME);
            sequences.extend(packet.into_iter().map(|event| event.sequence));
            frames += 1;
        }
        assert_eq!(frames, 65);
        assert_eq!(sequences, (1..=total).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn a_large_result_stays_atomic_and_reconnect_discards_the_previous_workspace() {
        let (tx, mut events) = RuntimeEvents::channel();
        let mut large = event(2);
        large.message = "测".repeat(BYTES_PER_FRAME);
        assert!(tx.send(vec![event(1), large, event(3)]).is_ok());
        assert_eq!(events.recv().await.unwrap().len(), 1);
        let packet = events.recv().await.unwrap();
        assert_eq!(packet.len(), 1);
        assert_eq!(packet[0].message.chars().count(), BYTES_PER_FRAME);
        let fresh = events.reconnect();
        assert!(tx.send(vec![event(4)]).is_err());
        assert!(fresh.send(vec![event(99)]).is_ok());
        let packet = events.recv().await.unwrap();
        assert_eq!(packet.len(), 1);
        assert_eq!(packet[0].sequence, 99);
    }

    #[tokio::test]
    async fn streaming_paste_and_approval_keep_their_own_order_and_drafts() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (gate, mut decision) = oneshot::channel();
        let send = |event| {
            assert!(
                tx.send(UiMessage::Agent(AgentEvent::ProviderProgress(event)))
                    .is_ok()
            )
        };
        for _ in 0..4_097 {
            send(ProviderEvent::TextDelta("中".to_owned()));
        }
        assert!(
            tx.send(UiMessage::Approval(
                "check".to_owned(),
                false,
                gate,
                false,
                false
            ))
            .is_ok()
        );
        send(ProviderEvent::ReasoningDelta("think".to_owned()));
        send(ProviderEvent::TextDelta("done".to_owned()));
        drop(tx);
        let mut app = App::new(Vec::new(), Language::En);
        app.running = true;
        let mut deferred = None;
        let mut frames = 0;
        let mut gate_seen = false;
        let mut tail = Vec::new();
        while let Some(mut message) = next_local(&mut rx, &mut deferred).await {
            if let Some((kind, text)) = delta(&mut message) {
                if gate_seen {
                    tail.push((kind, text.clone()));
                    continue;
                }
                assert_eq!(kind, StreamKind::Reply);
                assert!(text.chars().count() <= EVENTS_PER_FRAME);
                app.stream_transient(kind, text);
                frames += 1;
                if frames == 1 {
                    paste::route(&mut app, "草稿".to_owned());
                    paste::route(&mut app, "a long line\n".repeat(20_000));
                    assert_eq!(app.input.text(), "草稿");
                    assert_eq!(app.attachments.len(), 1);
                }
            } else if let UiMessage::Approval(action, always, reply, _, _) = message {
                assert_eq!(frames, 65);
                assert_eq!(
                    app.transient_thought.as_ref().unwrap().chars().count(),
                    4_097
                );
                app.enqueue_approval((action, always, reply));
                paste::route(&mut app, "yes".to_owned());
                gate_seen = true;
            } else {
                panic!("unrelated message");
            }
        }
        assert!(gate_seen && app.approval.is_some());
        assert!(matches!(
            decision.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(app.input.text(), "草稿yes");
        assert_eq!(
            tail,
            vec![
                (StreamKind::Reasoning, "think".into()),
                (StreamKind::Reply, "done".into())
            ]
        );
    }

    #[test]
    fn repeated_tool_completions_schedule_only_one_followup_scan_per_workspace() {
        let mut refresh = GitRefresh::default();
        let root = Path::new("root");
        let other = Path::new("other");
        assert!(refresh.begin(root));
        for _ in 0..10_000 {
            assert!(!refresh.begin(root));
        }
        assert!(refresh.begin(other));
        assert!(!refresh.finish(other));
        assert!(refresh.finish(root));
        assert!(refresh.begin(root));
        assert!(!refresh.finish(root));
    }
}
