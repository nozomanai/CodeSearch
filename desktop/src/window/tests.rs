use super::*;
use crate::{model::Controller, probe::Output};
use std::{
    fs, thread,
    time::{Duration, Instant},
};
use windows::Win32::UI::Controls::{EM_GETSEL, EM_SETSEL, RichEdit::*};

// Drive real child controls in an invisible test window. Never touch the user's
// single-instance mutex, desktop pipe, tray icon or saved panel configuration.
#[test]
fn search_fields_paging_json_and_index_settings() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("Game");
    fs::create_dir(&root)?;
    fs::write(root.join("DefaultEngine.ini"), "EngineMarker")?;
    fs::write(root.join("other.txt"), "CustomMarker")?;
    fs::create_dir(root.join("ThirdParty"))?;
    fs::write(root.join("ThirdParty/Library.h"), "VendorMarker")?;
    fs::write(root.join("Actor.generated.h"), "GeneratedMarker")?;
    fs::write(
        root.join("角色.cpp"),
        "void Tick() {\n    Player.Tick();\n}\n",
    )?;
    let view = View {
        controller: Controller::with_test_directory(&root)?,
        ..View::default()
    };
    // SAFETY: all handles are owned by this test thread, never shown or shared.
    let hwnd = unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            hInstance: instance,
            lpszClassName: w!("CodeSearch.Test.Panel"),
            lpfnWndProc: Some(procedure),
            ..Default::default()
        };
        ensure!(RegisterClassExW(&class) != 0);
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            &shell::title(),
            WS_POPUP,
            0,
            0,
            1050,
            690,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    assert!(edits::text(hwnd).ends_with(concat!(" v", env!("CARGO_PKG_VERSION"))));
    PANEL.with(|cell| {
        cell.replace(Some(Panel {
            hwnd,
            icon: HICON::default(),
            view,
            buttons: Buttons::default(),
            frame: None,
            dirty: true,
            interval: 0,
            deferred_error: None,
        }))
    });
    let draw = |w, h, scale| {
        access(|app| -> Result<Vec<Target>> {
            let mut frame = Surface::new(w, h, scale)?;
            let targets = frame.draw(|c| app.view.render(c));
            for t in &targets {
                let r = t.area.pixels(scale);
                assert!(
                    r.left >= 0 && r.top >= 0 && r.right <= w && r.bottom <= h,
                    "{:?}",
                    t.action
                );
            }
            app.buttons
                .update(hwnd, scale, targets.clone(), app.view.focus)?;
            app.frame = Some(frame);
            Ok(targets)
        })
        .unwrap()
    };
    let control = |targets: &[Target], action| {
        let i = targets.iter().position(|t| t.action == action).unwrap();
        // SAFETY: Buttons assigns 1-based IDs in display order.
        unsafe { GetDlgItem(Some(hwnd), i as i32 + 1).unwrap() }
    };
    let click = |button| {
        // SAFETY: the button is a child of the test window.
        unsafe {
            SendMessageW(button, BM_CLICK, None, None);
        }
    };
    let wait = || {
        let start = Instant::now();
        while access(|a| a.view.probe.busy()) == Some(true) {
            assert!(start.elapsed() < Duration::from_secs(8));
            thread::sleep(Duration::from_millis(5));
            access(|a| a.view.probe.poll());
        }
    };
    draw(1050, 690, 1.)?;
    let targets = draw(760, 540, 1.)?;
    click(control(&targets, Action::Page(Page::Search)));
    let targets = draw(760, 540, 1.)?;
    let query = control(&targets, Action::Edit(Field::Query));
    // SAFETY: SetWindowText copies each string and sends EN_CHANGE synchronously.
    unsafe {
        SetWindowTextW(query, w!("Tick"))?;
        SetWindowTextW(control(&targets, Action::Edit(Field::Limit)), w!("1"))?;
        SetWindowTextW(control(&targets, Action::Edit(Field::Context)), w!("1"))?;
    }
    let enter = MSG {
        hwnd: query,
        message: WM_KEYDOWN,
        wParam: WPARAM(VK_RETURN.0 as usize),
        ..Default::default()
    };
    assert!(buttons::preprocess(hwnd, &enter));
    wait();
    let targets = draw(760, 540, 1.)?;
    let output = control(&targets, Action::Edit(Field::Output));
    let result = edits::text(output).replace("\r\n", "\r");
    assert!(result.contains("1:6"));
    assert_eq!(
        result,
        access(|a| a.view.probe.text().replace("\r\n", "\r")).unwrap()
    );
    let keyword = result[..result.find("Tick").unwrap()]
        .encode_utf16()
        .count();
    // SAFETY: inspect the selection in the live, read-only native control.
    unsafe {
        SendMessageW(
            output,
            EM_SETSEL,
            Some(WPARAM(keyword)),
            Some(LPARAM(keyword as isize + 4)),
        );
        if rich_text::available() {
            let mut format = CHARFORMAT2W::default();
            format.Base.cbSize = size_of::<CHARFORMAT2W>() as u32;
            SendMessageW(
                output,
                EM_GETCHARFORMAT,
                Some(WPARAM(SCF_SELECTION as usize)),
                Some(LPARAM(&raw mut format as isize)),
            );
            assert!(format.Base.dwEffects.contains(CFE_BOLD));
            assert!(!format.Base.dwEffects.contains(CFE_AUTOBACKCOLOR));
        }
    }
    let targets = draw(1050, 690, 1.)?;
    assert_eq!(output, control(&targets, Action::Edit(Field::Output)));
    let targets = draw(1575, 1035, 1.5)?;
    assert_eq!(output, control(&targets, Action::Edit(Field::Output)));
    // SAFETY: the selection fits in the two 16-bit halves of the result.
    let selected = unsafe { SendMessageW(output, EM_GETSEL, None, None) }.0 as usize;
    assert_eq!((selected & 0xffff, selected >> 16), (keyword, keyword + 4));
    click(control(&targets, Action::Test(Call::Next)));
    wait();
    let targets = draw(1575, 1035, 1.5)?;
    assert!(edits::text(control(&targets, Action::Edit(Field::Output))).contains("2:12"));
    assert!(!edits::text(control(&targets, Action::Edit(Field::Cursor))).is_empty());
    for (tab, key) in [
        (Output::Request, "search_source"),
        (Output::Response, "returnedMatches"),
        (Output::Result, "2:12"),
    ] {
        click(control(&targets, Action::Output(tab)));
        let targets = draw(1050, 690, 1.)?;
        let displayed = edits::text(control(&targets, Action::Edit(Field::Output)));
        assert!(displayed.contains(key));
        assert_eq!(
            targets.iter().any(|t| t.action == Action::PayloadOnly),
            tab == Output::Response
        );
        if tab == Output::Response {
            let full: serde_json::Value = serde_json::from_str(&displayed)?;
            let inner: serde_json::Value =
                serde_json::from_str(full["result"]["content"][0]["text"].as_str().unwrap())?;
            click(control(&targets, Action::PayloadOnly));
            let targets = draw(760, 540, 1.)?;
            let decoded = edits::text(control(&targets, Action::Edit(Field::Output)));
            assert_eq!(serde_json::from_str::<serde_json::Value>(&decoded)?, inner);
            click(control(&targets, Action::PayloadOnly));
            let targets = draw(1575, 1035, 1.5)?;
            assert_eq!(
                edits::text(control(&targets, Action::Edit(Field::Output))),
                displayed
            );
        }
    }
    click(control(&targets, Action::MergeContext));
    let targets = draw(760, 540, 1.)?;
    assert!(edits::text(control(&targets, Action::Edit(Field::Cursor))).is_empty());
    // SAFETY: The limit control belongs to this test window.
    unsafe {
        SetWindowTextW(control(&targets, Action::Edit(Field::Limit)), w!("10"))?;
    }
    click(control(&targets, Action::Test(Call::Search)));
    wait();
    let targets = draw(760, 540, 1.)?;
    let merged = edits::text(control(&targets, Action::Edit(Field::Output)));
    assert!(merged.contains("1:6") && merged.contains("2:12"));
    assert_eq!(merged.matches("Tick").count(), 2);
    click(control(&targets, Action::MultiQuery));
    let targets = draw(760, 540, 1.)?;
    // SAFETY: The query control belongs to this test window.
    unsafe {
        SetWindowTextW(
            control(&targets, Action::Edit(Field::Query)),
            w!("Tick | Player"),
        )?;
    }
    click(control(&targets, Action::Test(Call::Search)));
    wait();
    let targets = draw(760, 540, 1.)?;
    let batch = edits::text(control(&targets, Action::Edit(Field::Output)));
    assert!(batch.contains("[1]") && batch.contains("[1, 2]"), "{batch}");
    click(control(&targets, Action::ResetTest));
    let targets = draw(760, 540, 1.)?;
    assert!(edits::text(control(&targets, Action::Edit(Field::Query))).is_empty());
    assert!(
        !targets
            .iter()
            .any(|t| t.action == Action::Edit(Field::Output))
    );
    click(control(&targets, Action::Page(Page::Index)));
    let targets = draw(760, 540, 1.)?;
    assert!(!targets.iter().any(|t| matches!(t.action, Action::Edit(_))));
    click(control(&targets, Action::EditExtensions));
    let targets = draw(760, 540, 1.)?;
    let field = control(&targets, Action::Edit(Field::Extensions));
    let defaults = codesearch::Config::DEFAULT_EXTENSIONS.join(", ");
    assert_eq!(edits::text(field), defaults);
    assert!(!buttons::preprocess(
        hwnd,
        &MSG {
            hwnd: field,
            ..enter
        }
    ));
    let replace = |field, text: &str| {
        edits::select_all(field);
        let text = HSTRING::from(text);
        // SAFETY: the edit copies this UTF-16 buffer synchronously and sends EN_CHANGE.
        unsafe {
            SendMessageW(
                field,
                windows::Win32::UI::Controls::EM_REPLACESEL,
                None,
                Some(LPARAM(text.as_ptr() as isize)),
            );
        }
    };
    replace(field, "txt");
    click(control(&targets, Action::CancelSettings));
    let targets = draw(1575, 1035, 1.5)?;
    click(control(&targets, Action::EditExtensions));
    let targets = draw(1575, 1035, 1.5)?;
    let field = control(&targets, Action::Edit(Field::Extensions));
    assert_eq!(edits::text(field), defaults);
    replace(field, ".TXT，txt");
    click(control(&targets, Action::SaveSettings));
    let wait_files = |count| {
        let start = Instant::now();
        loop {
            let ready = access(|app| {
                app.tick();
                assert!(app.deferred_error.is_none(), "{:?}", app.deferred_error);
                !app.view.controller.busy()
                    && app
                        .view
                        .controller
                        .report()
                        .is_some_and(|r| r.stats.files == count)
            });
            if ready == Some(true) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(8));
            thread::sleep(Duration::from_millis(5));
        }
    };
    wait_files(1);
    let settings: serde_json::Value = serde_json::from_slice(&fs::read(root.join("test.json"))?)?;
    assert_eq!(settings["extensions"], serde_json::json!(["txt"]));
    let targets = draw(760, 540, 1.)?;
    click(control(&targets, Action::EditExtensions));
    let targets = draw(760, 540, 1.)?;
    assert_eq!(
        edits::text(control(&targets, Action::Edit(Field::Extensions))),
        "txt"
    );
    click(control(&targets, Action::ResetSettings));
    let targets = draw(760, 540, 1.)?;
    assert_eq!(
        edits::text(control(&targets, Action::Edit(Field::Extensions))),
        defaults
    );
    click(control(&targets, Action::SaveSettings));
    wait_files(2);

    let targets = draw(760, 540, 1.)?;
    click(control(&targets, Action::EditIgnoreRules));
    let targets = draw(760, 540, 1.)?;
    let dirs = control(&targets, Action::Edit(Field::IgnoreDirs));
    let patterns = control(&targets, Action::Edit(Field::IgnorePatterns));
    assert!(edits::text(dirs).contains("ThirdParty"));
    assert!(edits::text(patterns).contains("*.generated.h"));
    replace(dirs, "");
    replace(patterns, "");
    click(control(&targets, Action::CancelSettings));
    let targets = draw(1575, 1035, 1.5)?;
    click(control(&targets, Action::EditIgnoreRules));
    let targets = draw(1575, 1035, 1.5)?;
    let dirs = control(&targets, Action::Edit(Field::IgnoreDirs));
    let patterns = control(&targets, Action::Edit(Field::IgnorePatterns));
    assert!(edits::text(dirs).contains("Content"));
    assert!(edits::text(patterns).contains("*.generated.h"));
    replace(dirs, "Cache，cache");
    replace(patterns, "DefaultEngine.ini\r\n**/Unused.cpp");
    click(control(&targets, Action::SaveSettings));
    wait_files(3);
    let settings: serde_json::Value = serde_json::from_slice(&fs::read(root.join("test.json"))?)?;
    assert_eq!(
        settings["ignore_rules"],
        serde_json::json!({
            "directories":["Cache"], "patterns":["DefaultEngine.ini","**/Unused.cpp"]
        })
    );
    let targets = draw(760, 540, 1.)?;
    click(control(&targets, Action::EditIgnoreRules));
    let targets = draw(760, 540, 1.)?;
    assert_eq!(
        edits::text(control(&targets, Action::Edit(Field::IgnoreDirs))),
        "Cache"
    );
    click(control(&targets, Action::ResetSettings));
    let targets = draw(760, 540, 1.)?;
    assert!(edits::text(control(&targets, Action::Edit(Field::IgnoreDirs))).contains("ThirdParty"));
    click(control(&targets, Action::SaveSettings));
    wait_files(2);
    assert!(!fs::read_to_string(root.join("test.json"))?.contains("ignore_rules"));
    PANEL.with(|cell| cell.take());
    // SAFETY: all child windows belong to this thread and are destroyed with hwnd.
    unsafe {
        DestroyWindow(hwnd)?;
    }
    Ok(())
}
