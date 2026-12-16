# NestRS Event Emitter macros

The `EventSubscriber` attribute registers Rust methods as Nest event subscribers.
`OnEvent` accepts string literals and named Rust event constants, with optional
`OnEventOptions`:

```rust,ignore
use event_emitter::{EventSubscriber, OnEventOptions};

const FILE_ATTACHED: &str = "file.attached";

#[derive(serde::Deserialize)]
struct FileAttached {
    file_id: String,
}

struct Subscriber;

#[EventSubscriber]
impl Subscriber {
    #[OnEvent(FILE_ATTACHED, OnEventOptions::default())]
    async fn file_attached(&self, #[EventPayload] payload: FileAttached) {
        let _ = payload.file_id;
    }
}
```

An explicit `#[EventPayload]` reads exactly one event argument into an owned
Serde payload. Without it, existing methods taking `&[serde_json::Value]` (or
no payload) keep their original behavior. Decoding errors follow the listener's
normal error policy. Use a runtime version with typed event payload support.
