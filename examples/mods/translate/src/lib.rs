// SPDX-License-Identifier: MIT

use codex_modloader::prelude::*;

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

codex_modloader::export_mod!(handlers = [english, chinese]);

#[cfg(test)]
mod tests {
    use super::*;
    use codex_modloader::testing::MockHost;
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
