#[test]
fn file_folder_and_background_verbs_resolve_to_the_registered_class() {
    let manifest = include_str!("../AppxManifest.xml");
    let class_id = manifest
        .split_once(r#"<com:Class Id=""#)
        .and_then(|(_, class)| class.split_once('"'))
        .map(|(id, _)| id)
        .expect("Explorer COM class registration");
    assert_eq!(class_id, "1e6daf2f-4a3b-4d29-9ea7-ed82888c16a2");

    for item_type in ["*", "Directory", r"Directory\Background"] {
        let declaration = format!(r#"<desktop5:ItemType Type="{item_type}">"#);
        let verbs = manifest
            .split_once(&declaration)
            .and_then(|(_, body)| body.split_once("</desktop5:ItemType>"))
            .map(|(verbs, _)| verbs)
            .unwrap_or_else(|| panic!("missing context menu for {item_type}"));
        assert!(verbs.contains(r#"Id="OpenWithWu""#));
        assert!(verbs.contains(&format!(r#"Clsid="{class_id}""#)));
    }
}
