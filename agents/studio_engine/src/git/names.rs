use std::path::PathBuf;

/// What a thread is called in the repository, before anything is created.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadNames {
    pub branch: String,
    /// Name given to `path_for_new_linked_worktree`.
    pub worktree: String,
    /// Relative to the root of the worktree.
    pub documents: PathBuf,
}

/// `attempt` starts at 1 and goes up while the branch, worktree or folder exists. A name that is
/// taken is left alone, whoever took it: two projects in one repository both count their threads
/// from 1.
pub fn thread_names(number: i64, name: &str, attempt: u32) -> ThreadNames {
    let mut label = format!("{number:02}-{}", slug(name));
    if attempt > 1 {
        label.push_str(&format!("-{attempt}"));
    }
    ThreadNames {
        branch: format!("moon/{label}"),
        worktree: format!("studio-{label}"),
        documents: PathBuf::from("docs/studio").join(label),
    }
}

fn slug(name: &str) -> String {
    const LONGEST: usize = 40;
    let mut slug = String::new();
    for character in name.chars().flat_map(char::to_lowercase) {
        match without_accent(character) {
            Some(letter) => slug.push(letter),
            None if is_combining(character) => {}
            None if slug.is_empty() || slug.ends_with('-') => {}
            None => slug.push('-'),
        }
    }
    slug.truncate(LONGEST);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "thread" } else { slug }.to_string()
}

/// macOS hands out text with the accents as characters of their own.
fn is_combining(character: char) -> bool {
    matches!(character, '\u{300}'..='\u{36f}')
}

fn without_accent(character: char) -> Option<char> {
    Some(match character {
        'a'..='z' | '0'..='9' => character,
        'à'..='å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ạ'..='ặ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' | 'ð' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ẹ'..='ệ' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ỉ' | 'ị' => 'i',
        'ĺ' | 'ļ' | 'ľ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ọ'..='ợ' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' | 'ß' => 's',
        'ţ' | 'ť' | 'ț' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ụ'..='ự' => 'u',
        'ý' | 'ÿ' | 'ŷ' | 'ỳ'..='ỹ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        _ => return None,
    })
}
