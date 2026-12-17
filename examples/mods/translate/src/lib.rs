// SPDX-License-Identifier: MIT

use codex_modloader::CanvasEvent;
use codex_modloader::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

// 两个改写处理器和状态栏共享当前方向。未分配区域时仍可在非交互模式翻译。
static WIDTH: AtomicU16 = AtomicU16::new(0);
static ENGLISH: AtomicBool = AtomicBool::new(true);

fn direction(cx: &Context) -> Result<()> {
    let columns = WIDTH.load(Ordering::Relaxed);
    if columns != 0 {
        cx.push_status(
            columns,
            if ENGLISH.load(Ordering::Relaxed) {
                "translate ZH -> EN"
            } else {
                "translate EN -> ZH"
            },
        )?;
    }
    Ok(())
}

#[codex_modloader::statusbar_right]
async fn indicator(cx: &Context, event: CanvasEvent) -> Result<Value> {
    WIDTH.store(event.columns(), Ordering::Relaxed);
    direction(cx)?;
    Ok(Value::Null)
}

#[derive(Deserialize)]
#[serde(crate = "codex_modloader::serde", default)]
#[derive(Default)]
struct Settings {
    backend: String,
    api_key: String,
}

#[derive(Deserialize)]
#[serde(crate = "codex_modloader::serde")]
struct Message {
    text: String,
    phase: String,
}

async fn translate(cx: &Context, msg: Message, target: &str) -> Result<Value> {
    if msg.phase != "final" || msg.text.is_empty() {
        return Ok(json!({}));
    }
    let settings: Settings = cx.config()?;
    let text = match settings.backend.as_str() {
        "" | "offline" => match (msg.text.as_str(), target) {
            ("你好世界", "en") => "Hello world".to_owned(),
            ("早上好", "en") => "Good morning".to_owned(),
            ("English answer", "zh") => "中文回复".to_owned(),
            ("Hello world", "zh") => "你好世界".to_owned(),
            ("Good morning", "zh") => "早上好".to_owned(),
            _ => return Ok(json!({})),
        },
        "service" => {
            cx.service::<String>(
                "translation-backend/translate",
                json!({
                    "text":msg.text,"target":target,"api_key":settings.api_key
                }),
            )
            .await?
        }
        _ => return Err(Status::InvalidArgument),
    };
    ENGLISH.store(target == "en", Ordering::Relaxed);
    direction(cx)?;
    Ok(json!({"text":text}))
}

#[codex_modloader::content_rewrite(resource = "user")]
async fn english(cx: &Context, msg: Message) -> Result<Value> {
    translate(cx, msg, "en").await
}

#[codex_modloader::display_rewrite(resource = "assistant", stream = "placeholder")]
async fn chinese(cx: &Context, msg: Message) -> Result<Value> {
    translate(cx, msg, "zh").await
}

codex_modloader::export_mod!(handlers = [english, chinese, indicator]);

#[cfg(test)]
mod tests {
    use super::*;
    use codex_modloader::testing::MockHost;
    #[test]
    fn status_tracks_direction_and_width() {
        let host = MockHost::new();
        let resize = |columns| {
            host.start(
                Event::Canvas,
                "translate/indicator",
                json!({"event":"resize","columns":columns,"rows":1}),
            )
        };
        assert_eq!(
            host.completion(resize(20)).unwrap().result(),
            Ok(Value::Null)
        );
        host.call("english", json!({"phase":"final","text":"你好世界"}))
            .unwrap();
        assert_eq!(host.last_frame().as_deref(), Some("translate ZH -> EN  "));
        host.call("chinese", json!({"phase":"final","text":"English answer"}))
            .unwrap();
        assert_eq!(host.last_frame().as_deref(), Some("translate EN -> ZH  "));
        resize(9);
        assert_eq!(host.last_frame().as_deref(), Some("translate"));
    }
    #[test]
    fn different_content_and_display_layers() {
        let host = MockHost::new();
        assert_eq!(
            host.call("english", json!({"phase":"final","text":"你好世界"})),
            Ok(json!({"text":"Hello world"}))
        );
        assert_eq!(
            host.call("chinese", json!({"phase":"batch","text":"English"})),
            Ok(json!({}))
        );
        assert_eq!(
            host.call("chinese", json!({"phase":"final","text":"English answer"})),
            Ok(json!({"text":"中文回复"}))
        );
        assert!(host.requests().is_empty());
    }
    #[test]
    fn only_explicit_service_gets_the_test_key() {
        let host = MockHost::with_config(json!({"backend":"service","api_key":"dummy"}));
        let h = host.start(
            Event::Service("english".into()),
            "",
            json!({"phase":"final","text":"测试"}),
        );
        let (id, (service, bytes)) = host.requests().pop_first().unwrap();
        assert_eq!(service, "translation-backend/translate");
        assert_eq!(
            codex_modloader::from_slice::<Value>(&bytes).unwrap(),
            json!({"api_key":"dummy","target":"en","text":"测试"})
        );
        host.send(id, Event::Complete(Status::Ok), "", br#""Test""#);
        assert_eq!(
            host.completion(h).unwrap().result(),
            Ok(json!({"text":"Test"}))
        );
    }
}
