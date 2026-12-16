use std::{env, error::Error, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let path = "../../assets/i18n/copy.csv";
    println!("cargo:rerun-if-changed={path}");
    let input = fs::read_to_string(path)?;
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            _ => field.push(character),
        }
    }
    if quoted || !field.is_empty() || !row.is_empty() {
        return Err("invalid or unterminated CSV row".into());
    }
    let mut output = String::from("static CATALOG: &[(&str, &str, &str)] = &[\n");
    for row in rows.iter().skip(1) {
        if row.len() != 4 {
            return Err("invalid CSV column count".into());
        }
        output.push_str(&format!("({:?}, {:?}, {:?}),\n", row[0], row[2], row[3]));
    }
    output.push_str("];\n");
    fs::write(
        PathBuf::from(env::var("OUT_DIR")?).join("catalog.rs"),
        output,
    )?;
    Ok(())
}
