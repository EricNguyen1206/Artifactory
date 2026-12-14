use util_macros::{line_endings, path, uri};

#[test]
fn platform_literals_distinguish_relative_paths_and_file_uris() {
    let (absolute, relative, file, lines) = if cfg!(windows) {
        (
            r"C:\src\main.rs",
            r"src\main.rs",
            "file:///C:/src/main.rs",
            "a\r\n\r\nb",
        )
    } else {
        (
            "/src/main.rs",
            "src/main.rs",
            "file:///src/main.rs",
            "a\n\nb",
        )
    };
    assert_eq!(path!("/src/main.rs"), absolute);
    assert_eq!(path!("src/main.rs"), relative);
    assert_eq!(uri!("file:///src/main.rs"), file);
    assert_eq!(uri!("https://example.org/src"), "https://example.org/src");
    assert_eq!(line_endings!("a\n\nb"), lines);
}
