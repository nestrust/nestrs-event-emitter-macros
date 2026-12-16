use event_emitter::{
    EventEmitter2, EventEmitterModule, EventSubscriber, OnEventOptions, OnOptions,
};
use nest_core::{
    Injectable, Module, NestFactory, NestFactoryOptions, injector::instance_wrapper::InjectionToken,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Mutex;

const ATTACHED: &str = "file.attached";
const REMOVED: &str = "file.removed";
const SCOPED: &str = "file.scoped";
const RAW: &str = "file.raw";

#[derive(Deserialize)]
struct FileAttached {
    id: String,
}

type RawArgs = [Value];

#[derive(Default)]
struct Listeners;
#[Injectable]
impl Listeners {}

static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[EventSubscriber]
impl Listeners {
    #[OnEvent(
        ATTACHED,
        OnEventOptions {
            on_options: OnOptions { async_listener: true, ..Default::default() },
            suppressErrors: Some(false),
            ..Default::default()
        },
    )]
    async fn attached(&self, #[EventPayload] payload: FileAttached) -> Result<(), &'static str> {
        if payload.id == "reject" {
            return Err("synthetic application error");
        }
        SEEN.lock().unwrap().push(payload.id);
        Ok(())
    }

    #[OnEvent(REMOVED)]
    fn removed(#[EventPayload] payload: FileAttached) {
        SEEN.lock().unwrap().push(payload.id);
    }

    #[OnEvent(RAW)]
    fn raw(&self, payload: &RawArgs) {
        assert_eq!(payload, &[json!("raw"), json!(42)]);
        SEEN.lock().unwrap().push("raw".into());
    }
}

#[derive(Default)]
struct ScopedListener;
#[Injectable(scope = REQUEST)]
impl ScopedListener {}
#[EventSubscriber]
impl ScopedListener {
    #[OnEvent(SCOPED)]
    async fn scoped(&self, #[EventPayload] payload: FileAttached) {
        SEEN.lock().unwrap().push(payload.id);
    }
}

#[derive(Default)]
#[Module(imports = [EventEmitterModule::forRoot(None)], providers = [Listeners, ScopedListener])]
struct Root;

#[tokio::test]
async fn named_typed_and_raw_listeners_are_discovered_by_nest() {
    let app = NestFactory::createApplicationContext(Root, NestFactoryOptions::default())
        .await
        .unwrap();
    let emitter = app
        .get(&InjectionToken::of::<EventEmitter2>(), None)
        .unwrap()
        .one()
        .unwrap()
        .downcast::<EventEmitter2>()
        .unwrap();
    assert_eq!(Listeners::event_listener_metadata().len(), 3);
    assert_eq!(
        emitter
            .emitAsync(ATTACHED, vec![json!({"id":"async"})])
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        emitter.emit(REMOVED, vec![json!({"id":"sync"})]).unwrap(),
        1
    );
    assert_eq!(emitter.emit(RAW, vec![json!("raw"), json!(42)]).unwrap(), 1);
    assert_eq!(
        emitter
            .emitAsync(SCOPED, vec![json!({"id":"scoped"})])
            .await
            .unwrap(),
        1
    );
    let failure = emitter
        .emitAsync(ATTACHED, vec![json!({"id":"reject"})])
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("synthetic application error"));
    for invalid in [
        vec![],
        vec![json!({"marker":"synthetic-private-sentinel"})],
        vec![json!({"id":"one"}), json!({"id":"two"})],
    ] {
        let failure = emitter.emitAsync(ATTACHED, invalid).await.unwrap_err();
        assert!(!failure.to_string().contains("synthetic-private-sentinel"));
    }
    assert_eq!(emitter.emit(REMOVED, Vec::new()).unwrap(), 1); // default suppressErrors
    assert_eq!(*SEEN.lock().unwrap(), ["async", "sync", "raw", "scoped"]);
    app.close(None).await.unwrap();
}
