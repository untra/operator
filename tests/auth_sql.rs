use std::path::Path;

#[test]
fn test_auth_sql_avoids_formatted_statements() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let formatted = regex::Regex::new(
        r##"(?i)format!\s*\(\s*r?\#*"\s*(SELECT|INSERT|UPDATE|DELETE|REPLACE|CREATE|ALTER|DROP|PRAGMA|WITH)\b"##,
    ).unwrap();
    let mut paths = vec![root.join("profiles.rs"), root.join("auth")];
    while let Some(path) = paths.pop() {
        if path.is_dir() {
            paths.extend(
                std::fs::read_dir(path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            assert!(
                !formatted.is_match(&source),
                "Use static SQL and bind values in {}",
                path.display()
            );
        }
    }
}
