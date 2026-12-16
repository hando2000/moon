use std::path::Path;

use crate::{GROK, GROK_PROFILE_ID, config_files};

#[test]
fn grok_uses_the_official_stdio_agent() {
    assert_eq!(GROK.id, GROK_PROFILE_ID);
    assert_eq!(GROK.program, "grok");
    assert_eq!(GROK.args, &["agent", "stdio"]);
}

#[test]
fn grok_config_files_are_files_not_the_config_directory() {
    let files = config_files(Path::new("/home/user"));
    assert_eq!(files, vec![Path::new("/home/user/.grok/auth.json").to_path_buf()]);
}
