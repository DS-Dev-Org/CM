// SPDX-License-Identifier: Apache-2.0
#![cfg(feature = "testing")]

use codex_modloader::prelude::*;

#[derive(Deserialize, JsonSchema)]
#[serde(crate = "codex_modloader::serde", deny_unknown_fields)]
struct GreetArgs {
    name: String,
}

/// Say hello to someone.
#[codex_modloader::tool]
fn greet(_cx: &Context, args: GreetArgs) -> Result<String> {
    if args.name.is_empty() {
        return Err(Status::InvalidArgument);
    }
    Ok(format!("hello, {}", args.name))
}

#[codex_modloader::input_rewrite(before=["other"], after=["first::edit"])]
async fn rewrite(_: &Context, args: Value) -> Result<Value> {
    Ok(json!({"text":args["text"].as_str().unwrap().to_uppercase()}))
}

#[codex_modloader::service(resource = "demo/probe")]
async fn probe(cx: &Context, args: Value) -> Result<Value> {
    match args.as_str() {
        Some("wait") => cx.sleep(std::time::Duration::from_millis(5)).await?,
        Some("echo") => return cx.service("other/echo", json!({"hello":true})).await,
        Some("error") => return Err(Status::Failed),
        Some("panic") => panic!("handler"),
        _ => {}
    }
    cx.config()
}

#[codex_modloader::model_request]
fn turn(_: &Context, _: Value) -> Result<Value> {
    Err(Status::Failed)
}

#[codex_modloader::context_section(resource = "demo__context")]
fn context(_: &Context, _: Value) -> Result<Value> {
    Err(Status::Failed)
}

#[codex_modloader::lifecycle(resource = "demo__life")]
fn life(cx: &Context, _: Value) -> Result<()> {
    if cx.event == Event::Unload && cx.config::<Value>()?["fail_stop"] == true {
        return Err(Status::Failed);
    }
    Ok(())
}

codex_modloader::export_mod!(
    tools = [greet],
    handlers = [probe, rewrite, turn, context, life],
    config = GreetArgs
);

#[cfg(test)]
mod tests {
    use super::*;
    use codex_modloader::testing::MockHost;

    #[test]
    fn authoring() {
        let host = MockHost::new();
        let declarations = host.declarations();
        assert_eq!(declarations[0]["description"], "Say hello to someone.");
        assert_eq!(
            declarations[0]["parameters"]["properties"]["name"]["type"],
            "string"
        );
        assert_eq!(declarations[2]["before"], json!(["other"]));
        assert_eq!(declarations[2]["after"], json!(["first::edit"]));
        assert_eq!(
            host.call_tool("greet", json!({"name":"cm"})),
            Ok(json!("hello, cm"))
        );
        assert_eq!(host.submit_input("hi").unwrap(), "HI");
        assert_eq!(
            host.call_tool("greet", json!({})),
            Err(Status::InvalidArgument)
        );
        for arg in ["error", "panic"] {
            assert_eq!(host.call("demo/probe", json!(arg)), Err(Status::Failed));
            assert!(host.call_tool("greet", json!({"name":"again"})).is_ok());
        }
    }

    #[test]
    fn failed_callbacks_and_exit_with_pending_request() {
        let host = MockHost::with_config(json!({"fail_stop":true}));
        for id in ["turn", "context"] {
            assert_eq!(host.call(id, json!({})), Err(Status::Failed));
        }
        assert_eq!(
            host.call_tool("greet", json!({"name":""})),
            Err(Status::InvalidArgument)
        );
        assert_eq!(
            host.call_tool("greet", json!({"name":"cm"})),
            Ok(json!("hello, cm"))
        );
        let pending = host.start(Event::Service("probe".into()), "", json!("wait"));
        let timer = *host.requests().keys().next().unwrap();
        let end = host.start(Event::Unload, "", Value::Null);
        assert_eq!(host.completion(end).unwrap().status, Status::Failed);
        host.send(timer, Event::Complete(Status::Ok), "", &[]);
        assert_eq!(host.completion(pending).unwrap().status, Status::Cancelled);
    }

    #[test]
    fn sdk_events_and_isolated_instances() {
        let a = MockHost::with_config(json!({"name":"a"}));
        let b = MockHost::with_config(json!({"name":"b"}));
        for event in [Event::Canvas, Event::Clipboard, Event::Paste, Event::Mouse] {
            let id = a.start(event, "probe", Value::Null);
            assert_eq!(a.completion(id).unwrap().result(), Ok(json!({"name":"a"})));
        }
        assert_eq!(b.call("probe", Value::Null), Ok(json!({"name":"b"})));
        let h = b.start(Event::Load, "", Value::Null);
        assert_eq!(b.completion(h).unwrap().status, Status::Ok);
        let h = b.start(Event::Service("probe".into()), "", json!("echo"));
        let req = b.requests().pop_first().unwrap();
        assert_eq!(req.1.0, "other/echo");
        b.send(req.0, Event::Complete(Status::Ok), "", b"42");
        b.send(req.0, Event::Complete(Status::Failed), "", &[]);
        b.cancel(h);
        assert_eq!(b.completion(h).unwrap().result(), Ok(json!(42)));
    }

    #[test]
    fn cancellation_deadline_and_late_completion() {
        let host = MockHost::new();
        for stop in [
            None,
            Some(MockHost::cancel as fn(&MockHost, u64)),
            Some(MockHost::timeout),
        ] {
            let h = host.start(Event::Service("demo/probe".into()), "", json!("wait"));
            assert!(host.completion(h).is_none());
            let (id, (name, data)) = host.requests().pop_first().unwrap();
            assert_eq!(name, "cm/timer");
            assert_eq!(data, 5u64.to_le_bytes());
            if let Some(stop) = stop {
                stop(&host, h);
            }
            host.send(id, Event::Complete(Status::Ok), "", &[]);
            assert_eq!(
                host.completion(h).unwrap().status,
                if stop.is_none() {
                    Status::Ok
                } else {
                    Status::Cancelled
                }
            );
        }
    }
}
