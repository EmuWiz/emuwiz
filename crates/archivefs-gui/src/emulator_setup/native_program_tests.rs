use super::*;

fn render(program: NativeProgram, state: &mut NativeProgramState) -> egui::FullOutput {
    let context = egui::Context::default();
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(360.0, 600.0),
            )),
            ..Default::default()
        },
        |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, program, state));
        },
    )
}

fn contains(output: &egui::FullOutput, needle: &str) -> bool {
    fn walk(shape: &egui::Shape, needle: &str) -> bool {
        match shape {
            egui::Shape::Text(text) => text.galley.text().contains(needle),
            egui::Shape::Vec(nested) => nested.iter().any(|s| walk(s, needle)),
            _ => false,
        }
    }
    output
        .shapes
        .iter()
        .any(|clipped| walk(&clipped.shape, needle))
}

#[test]
fn only_emulators_with_their_own_program_field_get_the_program_choice() {
    assert_eq!(
        NativeProgram::for_adapter("atari800"),
        Some(NativeProgram::Atari800)
    );
    assert_eq!(
        NativeProgram::for_adapter("caprice32"),
        Some(NativeProgram::Caprice32)
    );
    for system in PocketSystem::ALL {
        assert_eq!(
            NativeProgram::for_adapter(system.adapter_id()),
            Some(NativeProgram::Pocket(system))
        );
    }
    for other in ["hatari", "mesen", "pcsx2", "retroarch", ""] {
        assert_eq!(NativeProgram::for_adapter(other), None, "{other}");
    }
}

#[test]
fn the_card_offers_a_program_picker_and_says_where_the_rest_of_setup_is() {
    for (program, button) in [
        (NativeProgram::Caprice32, "Choose Caprice32 program…"),
        (NativeProgram::Atari800, "Choose Atari800 program…"),
    ] {
        let mut state = NativeProgramState::default();
        let output = render(program, &mut state);
        assert!(contains(&output, button), "{button}");
        assert!(contains(&output, "None selected"), "{button}");
        assert!(contains(&output, "Launch page"), "{button}");
    }
}

#[test]
fn phone_and_palm_cards_name_the_official_download_and_the_file_to_choose() {
    for (system, file) in [
        (PocketSystem::Phone, "freej2me_plus.jar"),
        (PocketSystem::Palm, "\"pumpkin\""),
    ] {
        let output = render(
            NativeProgram::Pocket(system),
            &mut NativeProgramState::default(),
        );
        assert!(contains(&output, "Official download page"), "{system:?}");
        assert!(contains(&output, file), "{system:?}");
    }
}

#[test]
fn a_refused_pick_is_reported_on_its_own_card_and_nothing_is_saved() {
    let mut state = NativeProgramState::default();
    // Tests resolve the scratch default setup path, which cannot be written;
    // a relative path is refused before that anyway.
    start_select(&mut state, NativeProgram::Caprice32, PathBuf::from("cap32"));
    let output = render(NativeProgram::Caprice32, &mut state);
    assert!(state.saving.is_none());
    assert!(contains(&output, "Nothing was changed"));
    let other = render(NativeProgram::Atari800, &mut state);
    assert!(!contains(&other, "Nothing was changed"));
}
