//! 可离线验证的翻译示例。只接受测试中的固定短语。
use codex_modloader::{Value, from_slice, json};
use std::sync::atomic::{AtomicUsize, Ordering};
static BATCHES: AtomicUsize = AtomicUsize::new(0);

pub fn handle(id: &[u8], bytes: &[u8]) -> Option<Value> {
    let request = from_slice::<Value>(bytes).ok()?;
    let text = request["text"].as_str().unwrap_or_default();
    let batch = request["phase"] == "batch";
    Some(match id {
        b"translate" if text == "你好世界" => json!({"text":"Hello world"}),
        // 若提交译文再次经过同一层，让请求断言能识别重复翻译。
        b"translate" if text == "Hello world" => json!({"text":"Unexpected second translation"}),
        b"edit" if text == "draft" => json!({"text":"Revised"}),
        b"suffix" => json!({"text":format!("{text}!")}),
        b"translate-display" if !batch && text == "English answer" => json!({"text":"中文回复"}),
        b"history" if !batch => json!({"text":format!("Recorded {text}")}),
        b"tool-args" => json!({"text":"{\"name\":\"Jamie\"}"}),
        b"tool-result" => json!({"text":"Recorded output"}),
        b"budget" if request["sample"].as_u64()? > 1 => json!({"cancel":"Turn budget exhausted"}),
        b"project" if request["cwd"].as_str()?.contains("cm-io-") => json!({
            "model":"cm-test-model","reasoning_effort":"high","reasoning_summary":"auto",
            "system":"Project instruction","context":["First segment"]}),
        b"extra" if request["model"] == "cm-test-model" => {
            json!({"system":"Extra instruction","context":["Second segment"]})
        }
        b"slow-display" if batch => {
            if BATCHES.fetch_add(1, Ordering::Relaxed) == 0
                && std::env::var_os("CM_TEST_NATIVE_CHILD").is_some()
            {
                // clean_child 为本次测试提供独立临时目录。收到第一批后才让生产者继续。
                std::fs::File::create_new(std::env::temp_dir().join("cm-first-batch")).unwrap();
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
            json!({})
        }
        b"slow-display" => {
            json!({"text":format!("Batches {}: {text}",BATCHES.load(Ordering::Relaxed))})
        }
        b"translate" | b"edit" | b"translate-display" | b"history" | b"budget" | b"project"
        | b"extra" => json!({}),
        _ => return None,
    })
}
