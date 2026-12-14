#![no_main]
use libfuzzer_sys::fuzz_target;
use navigator_core::decode::json_valid;
use navigator_core::logfmt::minify_json;

fuzz_target!(|data: &[u8]| {
    if json_valid(data).is_err() {
        return;
    }
    // serde_json stops at nesting depth 128; deeper input is skipped.
    let Ok(before) = serde_json::from_slice::<serde_json::Value>(data) else {
        return;
    };
    let min = minify_json(data);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&min).ok(),
        Some(before)
    );
});
