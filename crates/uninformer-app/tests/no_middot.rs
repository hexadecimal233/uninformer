#[test]
fn user_visible_sources_do_not_use_middot_chains() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let files = [
        root.join("uninformer-ui/src/lib.rs"),
        root.join("uninformer-tray/src/lib.rs"),
        root.join("uninformer-model/src/lib.rs"),
        root.join("uninformer-app/src/helper.rs"),
    ];
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        assert!(
            !source.contains('\u{00b7}'),
            "{} contains a middot chain; use rows, newlines or parentheses",
            file.display()
        );
    }
}
