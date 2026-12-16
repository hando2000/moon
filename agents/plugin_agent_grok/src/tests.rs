use crate::{GROK, GROK_PROFILE_ID};

#[test]
fn grok_uses_the_official_stdio_agent() {
    assert_eq!(GROK.id, GROK_PROFILE_ID);
    assert_eq!(GROK.program, "grok");
    assert_eq!(GROK.args, &["agent", "stdio"]);
}
