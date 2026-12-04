use super::*;
use queue_steer::{QueuedInputAlreadyDelivered, QueuedInputCommitting, QueuedSteer};
use willdeep_runtime_protocol::{QueueAction, UpdateTurnQueueParams};

#[test]
fn startup_reconciles_the_only_held_message_with_and_without_a_core_checkpoint() {
    for saved in [true, false] {
        let root =
            std::env::temp_dir().join(format!("runtime-queue-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("runtime-sessions.json");
        let store = RuntimeSessionStore::open(path.clone(), &root).unwrap();
        let session = store
            .create(CreateRuntimeSession {
                id: None,
                workspace: root.clone(),
                profile: None,
                model: None,
                config: None,
                title: Some("Queued input recovery".to_owned()),
            })
            .unwrap();
        let submission = CreateRuntimeTurn {
            team_control: None,
            request_id: uuid::Uuid::new_v4(),
            prompt: "Message awaiting a receipt".to_owned(),
            attachments: Vec::new(),
            origin_client: Some("cli".to_owned()),
            defer_until_released: true,
        };
        let (turn, _) = store.enqueue_turn(session.id, submission.clone()).unwrap();
        {
            let mut turns = store.turns_lock().unwrap();
            turns.get_mut(&turn.id).unwrap().queued_steer = Some(QueuedSteer::Committing);
            persist_turns(&store.turns_path, &turns).unwrap();
        }
        let action = |action| UpdateTurnQueueParams {
            session_id: session.id,
            action,
            message_id: Some(turn.id),
            text: Some("Edited message".to_owned()),
            expected_text: Some(submission.prompt.clone()),
        };
        for blocked in [
            QueueAction::Edit,
            QueueAction::Remove,
            QueueAction::Clear,
            QueueAction::SendNow,
            QueueAction::RunIndependently,
        ] {
            let error = store.update_turn_queue(&action(blocked)).unwrap_err();
            assert!(error.is::<QueuedInputCommitting>());
        }
        assert!(
            store
                .request_cancel(turn.id)
                .err()
                .unwrap()
                .is::<QueuedInputCommitting>()
        );
        if saved {
            let mut core = store.core.load_baselined(session.id).unwrap();
            let mut message = willdeep_core::Message::user(&submission.prompt);
            message.runtime_turn_id = Some(turn.id);
            core.messages.push(message);
            store.core.save(&mut core).unwrap();
        }
        assert!(store.schedulable_sessions().unwrap().is_empty());
        drop(store);

        let store = RuntimeSessionStore::open(path, &root).unwrap();
        assert!(store.schedulable_sessions().unwrap().is_empty());
        let queue = store.queued_messages(session.id).unwrap();
        let retry = store.enqueue_turn(session.id, submission.clone());
        if saved {
            assert!(queue.is_empty());
            assert!(store.list_turns(session.id).unwrap().is_empty());
            assert!(retry.unwrap_err().is::<QueuedInputAlreadyDelivered>());
            let records = load_turns(&store.turns_path).unwrap();
            assert!(
                records
                    .reject_delivered(session.id, submission.request_id)
                    .is_err()
            );
            // The previous reader expects an array of normal Turn rows. After
            // it rewrites the table, our extra receipt fields will be gone.
            let bytes = std::fs::read(&store.turns_path).unwrap();
            let legacy: Vec<StoredRuntimeTurn> = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(legacy.len(), 1);
            assert_eq!(legacy[0].metadata.id, turn.id);
            assert_eq!(legacy[0].metadata.request_id, submission.request_id);
            assert_eq!(legacy[0].metadata.status, RuntimeTurnStatus::Cancelled);
            assert!(legacy[0].prompt.is_empty());
            write_json_atomic(&store.turns_path, &legacy).unwrap();
            let reupgraded = load_turns(&store.turns_path).unwrap();
            assert!(reupgraded.is_empty());
            assert!(
                reupgraded
                    .reject_delivered(session.id, submission.request_id)
                    .is_err()
            );
            store.delete(session.id, session.id).unwrap();
            assert!(load_turns(&store.turns_path).unwrap().receipts.is_empty());
        } else {
            assert_eq!(queue.len(), 1);
            assert!(queue[0].held && queue[0].delivery_uncertain && !queue[0].can_edit);
            assert_eq!(retry.unwrap(), (turn.clone(), false));
            let records = load_turns(&store.turns_path).unwrap();
            assert_eq!(records[&turn.id].queued_steer, Some(QueuedSteer::Uncertain));
            assert!(store.update_turn_queue(&action(QueueAction::Edit)).is_err());
            assert!(store.claim_next(session.id).unwrap().is_none());
            let released = store
                .update_turn_queue(&action(QueueAction::SendNow))
                .unwrap();
            assert!(!released[0].held && !released[0].delivery_uncertain);
            assert_eq!(
                store.claim_next(session.id).unwrap().unwrap().metadata.id,
                turn.id
            );
        }
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }
}
