#![no_main]
use libfuzzer_sys::fuzz_target;
use navigator_core::topic::{check_filter, covers, matches, topic_error};

fuzz_target!(|input: (&str, &str, &str)| {
    let (filter, topic, sub) = input;
    if matches(filter, topic) {
        assert!(check_filter(filter).is_ok());
    }
    // A topic always matches itself as a filter if it is a valid filter.
    if check_filter(topic).is_ok() && !topic.contains(['+', '#']) && !topic.starts_with("$share/") {
        assert!(matches(topic, topic));
    }
    // If `sub` covers `filter` and `filter` matches a valid topic name, `sub` matches it too.
    if topic_error(topic).is_none() && covers(sub, filter) && matches(filter, topic) {
        assert!(matches(sub, topic));
    }
});
