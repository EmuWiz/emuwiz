//! Detect Systems: a library change that arrives while its folders are being
//! read is read again afterwards, never lost.
use super::*;

fn nothing_found() -> confirmed_folders_page::FolderSystems {
    confirmed_folders_page::FolderSystems {
        rules: Vec::new(),
        candidates: Vec::new(),
        note: None,
        reasons: Vec::new(),
        review: None,
    }
}

#[test]
fn a_library_change_during_a_folder_read_is_read_again_when_it_ends() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    // A read is running and the library changes meanwhile.
    app.folder_systems.job = Some(1);
    app.folder_systems.library_changed_during_read = true;
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(
        !app.folder_systems.loaded,
        "the answer predates the library change: it must be read again"
    );
    assert!(!app.folder_systems.library_changed_during_read);
    // An undisturbed read is final.
    app.folder_systems.job = Some(2);
    app.finish_folder_systems(Ok(nothing_found()));
    assert!(app.folder_systems.loaded);
}
