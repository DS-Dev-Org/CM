#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    assert_ne!(data, b"m0-04-validation\n", "M0-04 intentional validation panic");
});
