
#[cfg(test)]
mod eval_check {
    #[test]
    fn the_last_changed_row_is_found() {
        for (before, after, row) in [
            ("a\nb\nc", "a\nnew\nc", Some(1)),
            ("a\nb\nc", "a\nc", Some(1)),
            ("a\nc", "a\nx\ny\nc", Some(2)),
            ("a\nb\nc\nd", "x\nb\ny\nd", Some(2)),
            ("a\nb", "a\n", Some(1)),
            ("", "a\nb", Some(1)),
            ("\u{e9}", "\u{e9}", None),
        ] {
            assert_eq!(super::last_changed_row(before, after), row, "{before:?} {after:?}");
        }
    }

    #[test]
    fn the_event_has_the_place_of_the_write() {
        fn row(location: crate::AgentWriteLocation) -> u32 {
            let crate::AgentWriteLocation { row, .. } = location;
            row
        }
        fn emits<T: gpui::EventEmitter<crate::AgentWriteLocation>>() {}
        emits::<crate::AgentChangeTracker>();
        let _: fn(crate::AgentWriteLocation) -> u32 = row;
    }
}
