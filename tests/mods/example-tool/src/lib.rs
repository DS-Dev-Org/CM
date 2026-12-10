//! 验证测试库构建与缓存。真正的 mod 入口由新 ABI 提供。

#[unsafe(no_mangle)]
pub extern "C" fn cm_test_fixture() -> i32 {
    42
}
