use super::*;

const ORIGIN: &str = "https://media.example.test";
const VALUE: &str = "willdeep-fake-no-real-key-in-this-test";
const SERVICE: &str = "some-im";

fn home() -> PathBuf {
    std::env::temp_dir().join(format!("willdeep-secret-test-{}", Uuid::new_v4()))
}

async fn waiting(
    home: &Path,
    service: &'static str,
) -> (Uuid, tokio::task::JoinHandle<Result<Secret>>) {
    let path = home.to_owned();
    let task = tokio::spawn(async move { request(&path, service, ORIGIN, "Generate image").await });
    let id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(item) = pending(home).first() {
                return item.id;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (id, task)
}

#[test]
fn secrets_are_bounded_and_never_echoed_in_debug_or_errors() {
    let value = Secret::new(VALUE.into()).unwrap();
    assert_eq!(value.expose(), VALUE);
    assert!(!format!("{value:?}").contains(VALUE));
    for invalid in [
        "".to_owned(),
        " ".to_owned(),
        format!("{VALUE}\n"),
        format!("{VALUE}中"),
        "x".repeat(MAX_SECRET_BYTES + 1),
    ] {
        let err = Secret::new(invalid).unwrap_err();
        assert!(!format!("{err:?}").contains(VALUE));
    }
    assert!(Secret::new("x".repeat(MAX_SECRET_BYTES)).is_ok());
    for origin in [
        "http://media.example.test",
        "https://media.example.test/extra",
        "https://user@media.example.test",
        "https://media.example.test?param=x",
        "null",
    ] {
        assert!(Scope::new(&home(), SERVICE, origin).is_err());
    }
}

#[tokio::test]
async fn one_time_request_is_private_bound_to_home_and_not_replayable() {
    let root = home();
    let other = home();
    let (id, task) = waiting(&root, SERVICE).await;
    assert!(pending(&other).is_empty());
    assert!(!has_pending(&other, id));
    assert!(cancel(&other, id).is_err());
    assert!(provide(&other, id, VALUE.into(), false).await.is_err());
    assert!(provide(&root, id, " ".into(), false).await.is_err());
    assert!(has_pending(&root, id));
    assert!(
        request(&root, SERVICE, ORIGIN, "Other action")
            .await
            .is_err()
    );
    let wire = serde_json::to_string(&pending(&root)).unwrap();
    assert!(!wire.contains(VALUE));
    assert!(!wire.contains(&root.display().to_string()));
    provide(&root, id, VALUE.into(), false).await.unwrap();
    assert_eq!(task.await.unwrap().unwrap().expose(), VALUE);
    assert!(pending(&root).is_empty());
    assert!(provide(&root, id, VALUE.into(), true).await.is_err());
    assert!(!configured(&root, SERVICE, ORIGIN).await.unwrap());
    assert!(lookup(&root, SERVICE, ORIGIN).await.unwrap().is_none());
    assert!(!root.exists());
}

#[tokio::test]
async fn remembered_secret_can_be_updated_and_revoked_only_in_its_scope() {
    let root = home();
    let (id, task) = waiting(&root, SERVICE).await;
    provide(&root, id, VALUE.into(), true).await.unwrap();
    assert_eq!(task.await.unwrap().unwrap().expose(), VALUE);
    assert!(configured(&root, SERVICE, ORIGIN).await.unwrap());
    assert!(!configured(&home(), SERVICE, ORIGIN).await.unwrap());
    assert!(!configured(&root, "other", ORIGIN).await.unwrap());
    assert!(
        !configured(&root, SERVICE, "https://media.example.test:8443")
            .await
            .unwrap()
    );
    save(&root, SERVICE, ORIGIN, "replacement".into())
        .await
        .unwrap();
    let secret = tokio::time::timeout(
        Duration::from_secs(5),
        request(&root, SERVICE, ORIGIN, "Generate image"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(secret.expose(), "replacement");
    assert!(pending(&root).is_empty());
    delete(&root, SERVICE, ORIGIN).await.unwrap();
    delete(&root, SERVICE, ORIGIN).await.unwrap();
    assert!(!configured(&root, SERVICE, ORIGIN).await.unwrap());
    assert!(!root.exists());
}

#[tokio::test]
async fn storage_errors_leave_an_explicit_single_use_choice() {
    let root = home();
    let (id, task) = waiting(&root, "locked").await;
    let error = provide(&root, id, VALUE.into(), true).await.unwrap_err();
    assert!(!format!("{error:?}").contains(VALUE));
    assert!(has_pending(&root, id));
    provide(&root, id, VALUE.into(), false).await.unwrap();
    assert_eq!(task.await.unwrap().unwrap().expose(), VALUE);
    assert!(!configured(&root, "locked", ORIGIN).await.unwrap());
}

#[tokio::test]
async fn cancellation_abort_and_timeout_clean_up_without_a_grant() {
    let root = home();
    let (id, task) = waiting(&root, SERVICE).await;
    cancel(&root, id).unwrap();
    assert!(task.await.unwrap().is_err());
    assert!(!has_pending(&root, id));
    let (aborted, task) = waiting(&root, SERVICE).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!has_pending(&root, aborted));
    let err = request_for(&root, SERVICE, ORIGIN, "Image", Duration::from_millis(25))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("timed out"));
    assert!(pending(&root).is_empty());
    assert!(!configured(&root, SERVICE, ORIGIN).await.unwrap());
}
