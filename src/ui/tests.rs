use std::fs;

use gpui::{
    Entity, ExternalPaths, FileDropEvent, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, point, px,
};

use super::*;

struct Fixture {
    root: tempfile::TempDir,
    left: PathBuf,
    right: PathBuf,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let (left, right) = (root.path().join("left"), root.path().join("right"));
    for dir in [&left, &right] {
        fs::create_dir(dir).unwrap();
    }
    for name in ["a.txt", "b.txt", "議事録.txt"] {
        fs::write(left.join(name), name).unwrap();
    }
    Fixture { root, left, right }
}

fn open(f: &Fixture, cx: &mut TestAppContext) -> (Entity<Filer>, VisualTestContext) {
    cx.executor().allow_parking();
    let (config, dirs) = (Config::default(), [f.left.clone(), f.right.clone()]);
    let keymap = config.keymap().unwrap();
    let (filer, cx) =
        cx.add_window_view(|window, cx| Filer::new(dirs, config, keymap, None, window, cx));
    cx.run_until_parked();
    (filer, cx)
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn current(filer: &Entity<Filer>, cx: &VisualTestContext) -> String {
    filer.read_with(cx, |filer, _| {
        filer.sides[filer.active]
            .pane
            .current()
            .unwrap()
            .name
            .to_string()
    })
}

#[gpui::test]
fn marked_files_go_to_the_other_pane_and_undo_brings_moves_back(cx: &mut TestAppContext) {
    let f = fixture();
    let (_, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("space space g m");
    assert_eq!(names(&f.right), ["a.txt", "b.txt"]);
    assert_eq!(names(&f.left), ["議事録.txt"]);
    cx.simulate_keystrokes("u");
    assert_eq!(names(&f.left), ["a.txt", "b.txt", "議事録.txt"]);
    assert!(names(&f.right).is_empty());
}

#[gpui::test]
fn paths_and_names_go_to_the_clipboard(cx: &mut TestAppContext) {
    let f = fixture();
    fs::create_dir(f.left.join("dir")).unwrap();
    fs::write(f.left.join("dir").join("x.txt"), "").unwrap();
    let (_, mut cx) = open(&f, cx);
    let copied = |cx: &mut VisualTestContext, keys: &str| {
        cx.simulate_keystrokes(keys);
        #[allow(deprecated)]
        let item = cx.update(|_, cx| cx.read_from_clipboard());
        item.unwrap().text().unwrap()
    };
    let shown = |path: PathBuf| path.display().to_string();
    let (left, dir) = (shown(f.left.clone()), shown(f.left.join("dir")));

    cx.simulate_keystrokes("shift-g");
    assert_eq!(copied(&mut cx, "y p"), shown(f.left.join("議事録.txt")));
    assert_eq!(copied(&mut cx, "y n"), "議事録.txt");
    assert_eq!(copied(&mut cx, "y d"), left);

    // A directory and a file in it are both marked.
    cx.simulate_keystrokes("g g o");
    let paths = [
        dir.clone(),
        shown(f.left.join("dir").join("x.txt")),
        shown(f.left.join("a.txt")),
    ];
    assert_eq!(copied(&mut cx, "g g v j j v y p"), paths.join("\n"));
    assert_eq!(copied(&mut cx, "g g v j j v y n"), "dir\nx.txt\na.txt");
    assert_eq!(copied(&mut cx, "g g v j j v y d"), format!("{left}\n{dir}"));

    // Nothing to name in an empty directory, but it has a path.
    let right = shown(f.right.clone());
    cx.simulate_keystrokes("tab");
    assert_eq!(copied(&mut cx, "y d"), right);
    assert_eq!(copied(&mut cx, "y p"), right, "left as it was");
}

#[gpui::test]
fn cut_moves_only_when_pasted(cx: &mut TestAppContext) {
    let f = fixture();
    let (_, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("v j d");
    assert_eq!(names(&f.left).len(), 3);
    cx.simulate_keystrokes("tab p");
    assert_eq!(names(&f.right), ["a.txt", "b.txt"]);
    assert_eq!(names(&f.left), ["議事録.txt"]);
}

#[gpui::test]
fn taken_names_are_asked_about_before_anything_is_copied(cx: &mut TestAppContext) {
    let f = fixture();
    fs::write(f.right.join("a.txt"), "old").unwrap();
    let (_, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("ctrl-a g c");
    assert_eq!(names(&f.right), ["a.txt"], "waits for the answer");
    // Keys that are no answer do nothing, including ones that are commands otherwise.
    cx.simulate_keystrokes("q b");
    assert_eq!(
        names(&f.right),
        ["a (1).txt", "a.txt", "b.txt", "議事録.txt"]
    );
    assert_eq!(fs::read_to_string(f.right.join("a.txt")).unwrap(), "old");
}

#[gpui::test]
fn renaming_edits_the_name_before_the_extension(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("c w");
    cx.simulate_input("のコピー");
    cx.simulate_keystrokes("enter");
    assert_eq!(names(&f.left), ["aのコピー.txt", "b.txt", "議事録.txt"]);
    assert_eq!(current(&filer, &cx), "aのコピー.txt");
    // The keys work again after the prompt.
    cx.simulate_keystrokes("j");
    assert_eq!(current(&filer, &cx), "b.txt");
}

#[gpui::test]
fn creating_with_a_trailing_slash_makes_a_directory(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("a");
    cx.simulate_input("new/");
    cx.simulate_keystrokes("enter");
    assert!(f.left.join("new").is_dir());
    assert_eq!(current(&filer, &cx), "new");
    cx.simulate_keystrokes("u");
    assert!(!f.left.join("new").exists());
    cx.simulate_keystrokes("a");
    cx.simulate_input("../escape");
    cx.simulate_keystrokes("enter");
    assert!(!f.root.path().join("escape").exists());
}

#[gpui::test]
fn searching_moves_as_you_type_and_escape_goes_back(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("j /");
    cx.simulate_input("giji");
    assert_eq!(current(&filer, &cx), "議事録.txt");
    cx.simulate_keystrokes("escape");
    assert_eq!(current(&filer, &cx), "b.txt");
    cx.simulate_keystrokes("/");
    cx.simulate_input("txt");
    cx.simulate_keystrokes("enter n");
    assert_eq!(current(&filer, &cx), "議事録.txt");
}

#[gpui::test]
fn leaving_a_directory_puts_the_cursor_on_it(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("tab h");
    assert_eq!(current(&filer, &cx), "right");
}

#[gpui::test]
fn files_go_into_directories_opened_in_place(cx: &mut TestAppContext) {
    let f = fixture();
    fs::create_dir_all(f.right.join("sub/deep")).unwrap();
    fs::write(f.right.join("sub/x.txt"), "x").unwrap();
    let (filer, mut cx) = open(&f, cx);
    let shown = |side: usize, cx: &VisualTestContext| {
        filer.read_with(cx, |filer, _| {
            let rows = filer.sides[side].pane.rows.iter();
            let rows = rows.map(|row| format!("{}{}", "-".repeat(row.depth), row.entry.name));
            rows.collect::<Vec<_>>().join(" ")
        })
    };
    // Into the directory the cursor of the other pane is on, as it is open.
    cx.simulate_keystrokes("tab o");
    cx.simulate_keystrokes("tab g m");
    assert_eq!(shown(0, &cx), "b.txt 議事録.txt");
    assert_eq!(shown(1, &cx), "sub -deep -a.txt -x.txt");
    // Next to the cursor.
    cx.simulate_keystrokes("y y tab shift-g p");
    assert_eq!(shown(1, &cx), "sub -deep -a.txt -b.txt -x.txt");
    assert_eq!(current(&filer, &cx), "b.txt");
    cx.simulate_keystrokes("a");
    cx.simulate_input("new/");
    cx.simulate_keystrokes("enter");
    assert!(f.right.join("sub/new").is_dir());
    assert_eq!(current(&filer, &cx), "new");
    // The name of the open directory changes, and it stays open.
    cx.simulate_keystrokes("g g c w");
    cx.simulate_input("2");
    cx.simulate_keystrokes("enter");
    assert_eq!(shown(1, &cx), "sub2 -deep -new -a.txt -b.txt -x.txt");
    cx.simulate_keystrokes("u");
    assert_eq!(shown(1, &cx), "sub -deep -new -a.txt -b.txt -x.txt");
    // What is marked inside a marked directory goes with it.
    cx.simulate_keystrokes("ctrl-a g c");
    assert_eq!(names(&f.left), ["b.txt", "sub", "議事録.txt"]);
    assert_eq!(names(&f.left.join("sub")).len(), 5);
    // Out of the directory, then out of the pane's.
    cx.simulate_keystrokes("shift-g h");
    assert_eq!(shown(1, &cx), "sub");
    assert_eq!(current(&filer, &cx), "sub");
    cx.simulate_keystrokes("h");
    assert_eq!(current(&filer, &cx), "right");
}

#[gpui::test]
fn moving_into_an_open_directory_rejects_replacement_before_confirmation(cx: &mut TestAppContext) {
    let f = fixture();
    let dest = f.right.join("sub");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("a.txt"), "existing").unwrap();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("tab o");
    cx.simulate_keystrokes("tab g m");
    assert!(filer.read_with(&cx, |filer, _| {
        matches!(
            filer.prompt,
            Some(Prompt::Confirm(Confirm::Conflict { .. }))
        )
    }));

    fs::rename(&dest, f.right.join("old")).unwrap();
    fs::create_dir(&dest).unwrap();
    cx.simulate_keystrokes("b");
    assert!(dest.join("a.txt").symlink_metadata().is_err());
    assert_eq!(fs::read_to_string(f.left.join("a.txt")).unwrap(), "a.txt");
}

#[gpui::test]
fn moving_into_an_unlisted_directory_requires_retry(cx: &mut TestAppContext) {
    for paste in [false, true] {
        let f = fixture();
        let dest = f.right.join("sub");
        fs::create_dir(&dest).unwrap();
        let (filer, mut cx) = open(&f, cx);
        cx.simulate_keystrokes("space space");
        if paste {
            cx.simulate_keystrokes("d d tab");
        }

        // Hold back the expanded listing and replace the destination before any probe can run.
        filer.update(&mut cx, |filer, _| {
            assert!(filer.sides[1].pane.toggle_open());
        });
        let old = f.right.join("old");
        fs::rename(&dest, &old).unwrap();
        fs::create_dir(&dest).unwrap();
        let keys = if paste { "p" } else { "g m" };
        cx.simulate_keystrokes(keys);
        assert!(names(&old).is_empty());
        assert!(names(&dest).is_empty());
        assert_eq!(names(&f.left), ["a.txt", "b.txt", "議事録.txt"]);

        // Reading the replacement is not consent to move into it; a fresh command is needed.
        cx.simulate_keystrokes("ctrl-l");
        assert!(names(&dest).is_empty());
        cx.simulate_keystrokes(keys);
        assert_eq!(names(&dest), ["a.txt", "b.txt"]);
        assert_eq!(names(&f.left), ["議事録.txt"]);
    }
}

#[cfg(any(unix, windows))]
#[gpui::test]
fn marked_paths_through_directory_links_transfer_independently(cx: &mut TestAppContext) {
    #[cfg(unix)]
    use std::os::unix::fs::symlink as symlink_dir;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_dir;

    for (nested, keys, moves) in [
        (false, "g c", false),
        (false, "g m", true),
        (false, "d tab p", true),
        (true, "g c", false),
        (true, "g m", true),
        (true, "d d tab p", true),
    ] {
        let f = fixture();
        let target = f.root.path().join("target");
        let relative_link = if nested { "dir/link" } else { "link" };
        let link = f.left.join(relative_link);
        if nested {
            fs::create_dir(f.left.join("dir")).unwrap();
            fs::write(f.left.join("dir/ordinary"), "goes with dir").unwrap();
        }
        fs::create_dir(&target).unwrap();
        fs::write(target.join("child"), "selected through the link").unwrap();
        let created = symlink_dir(&target, &link);
        #[cfg(windows)]
        if created
            .as_ref()
            .is_err_and(|e| e.raw_os_error() == Some(1314))
        {
            eprintln!("Skipping directory symlink test: symlink creation needs Developer Mode");
            return;
        }
        created.unwrap();

        let (filer, mut cx) = open(&f, cx);
        cx.simulate_keystrokes("o");
        if nested {
            cx.simulate_keystrokes("j o");
            cx.simulate_keystrokes("g g space j space");
        } else {
            cx.simulate_keystrokes("v j");
            assert_eq!(current(&filer, &cx), "child", "{keys}");
        }
        cx.simulate_keystrokes(keys);
        let result = f.right.join(relative_link).symlink_metadata();
        assert!(
            result.is_ok_and(|metadata| metadata.is_symlink()),
            "{relative_link}, {keys}: {:?}",
            filer.read_with(&cx, |filer, _| {
                filer
                    .log
                    .lines
                    .iter()
                    .map(|line| line.text.clone())
                    .collect::<Vec<_>>()
            })
        );
        assert_eq!(
            fs::read_to_string(f.right.join("child")).unwrap(),
            "selected through the link"
        );
        if nested {
            assert_eq!(names(&f.right.join("dir")), ["link", "ordinary"]);
        }
        assert_eq!(link.exists(), !moves);
        assert_eq!(target.join("child").exists(), !moves);
    }
}

#[gpui::test]
fn the_other_pane_shows_the_same_row_of_the_tree(cx: &mut TestAppContext) {
    let f = fixture();
    fs::create_dir(f.left.join("sub")).unwrap();
    fs::write(f.left.join("sub/x.txt"), "x").unwrap();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("g g o");
    cx.simulate_keystrokes("j g o tab");
    assert_eq!(current(&filer, &cx), "x.txt");
    cx.simulate_keystrokes("z shift-m");
    assert_eq!(current(&filer, &cx), "sub");
    let arrow = cx.debug_bounds("side-1").unwrap().origin + point(px(28.), px(42.));
    cx.simulate_click(arrow, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("j");
    assert_eq!(current(&filer, &cx), "x.txt");
}

#[gpui::test]
fn a_directory_deleted_elsewhere_falls_back_to_its_parent(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    fs::remove_dir(&f.right).unwrap();
    cx.simulate_keystrokes("ctrl-l");
    filer.read_with(&cx, |filer, _| {
        assert_eq!(filer.sides[1].pane.dir, f.root.path())
    });
}

#[gpui::test]
fn trashing_asks_first(cx: &mut TestAppContext) {
    let f = fixture();
    let (_, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("shift-d n");
    assert_eq!(names(&f.left).len(), 3);
}

#[gpui::test]
fn files_dropped_from_the_os_are_copied_into_the_pane_under_the_pointer(cx: &mut TestAppContext) {
    let f = fixture();
    let outside = f.root.path().join("外から.txt");
    fs::write(&outside, "x").unwrap();
    let (_, mut cx) = open(&f, cx);
    let position = cx.debug_bounds("side-1").unwrap().center();
    cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths([outside.clone()].into_iter().collect()),
    });
    cx.simulate_event(FileDropEvent::Pending { position });
    cx.simulate_event(FileDropEvent::Submit { position });
    assert_eq!(names(&f.right), ["外から.txt"]);
    assert!(outside.exists());
}

#[gpui::test]
fn bookmarks_are_set_listed_and_removed(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    let dir = |cx: &VisualTestContext| {
        filer.read_with(cx, |filer, _| filer.sides[filer.active].pane.dir.clone())
    };
    cx.simulate_keystrokes("m q tab ' escape");
    assert_eq!(dir(&cx), f.right, "Escape goes nowhere");
    cx.simulate_keystrokes("'");
    assert!(cx.debug_bounds("bookmarks").is_some());
    cx.simulate_keystrokes("q");
    assert_eq!(dir(&cx), f.left);
    assert!(cx.debug_bounds("bookmarks").is_none());
    cx.simulate_keystrokes("h :");
    cx.simulate_input("delmarks q");
    cx.simulate_keystrokes("enter ' q");
    assert_eq!(dir(&cx), f.root.path());
}

#[gpui::test]
fn background_refresh_does_not_expand_a_visual_rename(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("v j");
    fs::write(f.left.join("0.txt"), "").unwrap();
    fs::write(f.right.join("pasted.txt"), "").unwrap();
    filer.update(&mut cx, |filer, cx| filer.request_refresh(cx));
    cx.run_until_parked();

    filer.read_with(&cx, |filer, _| {
        assert_eq!(&*filer.sides[1].pane.rows[0].entry.name, "pasted.txt");
    });
    cx.simulate_keystrokes("shift-r");
    cx.run_until_parked();
    filer.read_with(&cx, |filer, _| {
        let file = filer
            .name_edit
            .as_ref()
            .unwrap()
            .dir
            .path()
            .join("rename.txt");
        let text = fs::read_to_string(file).unwrap();
        assert_eq!(text.lines().collect::<Vec<_>>(), ["a.txt", "b.txt"]);
        assert_eq!(&*filer.sides[0].pane.rows[0].entry.name, "0.txt");
    });
}

#[gpui::test]
fn names_edited_in_the_editor_are_applied_after_asking(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    let mut time = std::time::SystemTime::now();
    let mut save = |text: &str, cx: &VisualTestContext| {
        let file = filer.read_with(cx, |filer, _| {
            let edit = filer.name_edit.as_ref().unwrap();
            edit.dir.path().join("rename.txt")
        });
        fs::write(&file, text).unwrap();
        // Two saves in a test can be closer together than the clock of the file system ticks.
        time += std::time::Duration::from_secs(1);
        let saved = fs::File::options().write(true).open(&file).unwrap();
        saved.set_modified(time).unwrap();
        file
    };
    let settle = |cx: &mut VisualTestContext| {
        for _ in 0..4 {
            cx.advance_clock(std::time::Duration::from_millis(400));
            cx.run_until_parked();
        }
    };
    let asked = |cx: &VisualTestContext| {
        filer.read_with(cx, |filer, _| {
            matches!(filer.prompt, Some(Prompt::Confirm(Confirm::Rename { .. })))
        })
    };
    cx.simulate_keystrokes("shift-r");
    save("one line\n", &cx);
    settle(&mut cx);
    assert!(!asked(&cx), "refused");
    save("b.txt\na.txt\n議事録.txt\n", &cx);
    settle(&mut cx);
    assert!(asked(&cx));
    // Declined, then saved again as it is, then with something else.
    cx.simulate_keystrokes("n");
    assert!(!asked(&cx));
    save("b.txt\na.txt\n議事録.txt\n", &cx);
    settle(&mut cx);
    assert!(asked(&cx), "the same names can be saved again");
    let file = save("b.txt\na.txt\n新.txt\n", &cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(fs::read_to_string(f.left.join("a.txt")).unwrap(), "a.txt");
    assert_eq!(names(&f.left), ["a.txt", "b.txt", "議事録.txt"]);
    settle(&mut cx);
    assert!(asked(&cx), "the newer save needs its own approval");
    cx.simulate_keystrokes("y");
    cx.run_until_parked();
    assert_eq!(names(&f.left), ["a.txt", "b.txt", "新.txt"]);
    assert_eq!(fs::read_to_string(f.left.join("a.txt")).unwrap(), "b.txt");
    assert!(!file.exists(), "the list is gone");
    cx.simulate_keystrokes("u");
    assert_eq!(names(&f.left), ["a.txt", "b.txt", "議事録.txt"]);
    assert_eq!(fs::read_to_string(f.left.join("a.txt")).unwrap(), "a.txt");
}

fn preview(filer: &Entity<Filer>, cx: &VisualTestContext) -> Option<String> {
    filer.read_with(cx, |filer, _| filer.preview.as_ref()?.text())
}

#[gpui::test]
fn the_preview_follows_the_cursor_and_the_active_pane(cx: &mut TestAppContext) {
    let f = fixture();
    fs::write(f.right.join("other.txt"), "other").unwrap();
    let (filer, mut cx) = open(&f, cx);
    let settle = |cx: &mut VisualTestContext| {
        cx.advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
    };
    cx.simulate_keystrokes("w");
    assert_eq!(preview(&filer, &cx).as_deref(), Some("a.txt"));
    assert!(cx.debug_bounds("side-1").is_none(), "takes the other pane");
    cx.simulate_keystrokes("shift-g");
    settle(&mut cx);
    assert_eq!(preview(&filer, &cx).as_deref(), Some("議事録.txt"));
    // A file changed elsewhere is read again.
    fs::write(f.left.join("議事録.txt"), "changed").unwrap();
    cx.simulate_keystrokes("ctrl-l");
    settle(&mut cx);
    assert_eq!(preview(&filer, &cx).as_deref(), Some("changed"));
    cx.simulate_keystrokes("tab");
    settle(&mut cx);
    assert_eq!(preview(&filer, &cx).as_deref(), Some("other"));
    // Files still go to the directory behind the preview.
    cx.simulate_keystrokes("g c");
    assert!(f.left.join("other.txt").exists());
    cx.simulate_keystrokes("w");
    assert!(cx.debug_bounds("side-0").is_some());
    assert_eq!(preview(&filer, &cx), None);
}

#[gpui::test]
fn images_next_to_the_cursor_are_read_ahead(cx: &mut TestAppContext) {
    let f = fixture();
    let png = |side: u32| {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(side, side)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        png.into_inner()
    };
    for name in ["1.png", "2.png", "3.png", "4.png", "5.png"] {
        fs::write(f.left.join(name), png(8)).unwrap();
    }
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("g g w");
    cx.run_until_parked();
    assert_eq!(preview(&filer, &cx).as_deref(), Some("(image 1.png)"));
    // The clock stands still, so whatever still has to be read doesn't show.
    cx.simulate_keystrokes("j");
    assert_eq!(preview(&filer, &cx).as_deref(), Some("(image 2.png)"));
    cx.simulate_keystrokes("k");
    assert_eq!(preview(&filer, &cx).as_deref(), Some("(image 1.png)"));
    cx.simulate_keystrokes("5 shift-g");
    cx.run_until_parked();
    assert_eq!(preview(&filer, &cx).as_deref(), Some("(image 1.png)"));
    cx.advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(preview(&filer, &cx).as_deref(), Some("(image 5.png)"));

    // What was kept of a file that has changed since is not shown.
    fs::write(f.left.join("1.png"), "text now").unwrap();
    cx.simulate_keystrokes("ctrl-l");
    cx.run_until_parked();
    cx.simulate_keystrokes("g g");
    cx.advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(preview(&filer, &cx).as_deref(), Some("text now"));
}

#[gpui::test]
fn read_ahead_reaches_later_images_under_cache_pressure(cx: &mut TestAppContext) {
    let svg = |width, height| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"><rect width="1" height="1"/></svg>"#
        )
    };
    for (first, second) in [
        ((3000, 3000), (8, 8)),
        ((5000, 3000), (8, 8)),
        ((2900, 2900), (2900, 2900)),
    ] {
        let f = fixture();
        for (name, (width, height)) in [("0.svg", (8, 8)), ("2.svg", first), ("3.svg", second)] {
            fs::write(f.left.join(name), svg(width, height)).unwrap();
        }
        fs::write(f.left.join("1.txt"), "selected").unwrap();

        let (filer, mut cx) = open(&f, cx);
        cx.simulate_keystrokes("g g j w");
        cx.run_until_parked();
        assert_eq!(preview(&filer, &cx).as_deref(), Some("selected"));

        // The image above the cursor is read last and shows without a clock advance.
        cx.simulate_keystrokes("k");
        assert_eq!(preview(&filer, &cx).as_deref(), Some("(image 0.svg)"));
    }
}

#[gpui::test]
fn closing_the_log_with_the_mouse_drops_an_unfinished_key(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("g l g");
    let strip = cx.debug_bounds("log-strip").unwrap().center();
    cx.simulate_click(strip, Modifiers::none());
    assert!(cx.debug_bounds("log-view").is_none());
    cx.simulate_keystrokes("m");
    assert!(
        filer.read_with(&cx, |filer, _| matches!(
            filer.prompt,
            Some(Prompt::Bookmark { set: true })
        )),
        "`m` starts a bookmark, not the rest of `gm`"
    );
    assert_eq!(names(&f.right), Vec::<String>::new());
}

#[gpui::test]
fn the_log_view_keeps_earlier_messages(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    filer.update(&mut cx, |filer, cx| {
        for n in 0..1000 {
            filer.log(Level::Info, format!("line {n}"), cx);
        }
    });
    let top = |cx: &VisualTestContext| {
        filer.read_with(cx, |filer, _| {
            let ix = filer.log.view.as_ref()?.logical_scroll_top().item_ix;
            Some(filer.log.lines.get(ix).map(|line| line.text.to_string()))
        })
    };
    cx.simulate_keystrokes("g l");
    assert!(cx.debug_bounds("log-view").is_some());
    cx.simulate_keystrokes("g g");
    filer.update(&mut cx, |filer, cx| {
        for n in 1000..1200 {
            filer.log(Level::Info, format!("line {n}"), cx);
        }
    });
    assert_eq!(top(&cx), Some(Some("line 0".into())));
    cx.simulate_keystrokes("ctrl-d");
    assert_ne!(top(&cx), Some(Some("line 0".into())));
    // Moving in the log doesn't move the cursor, and neither do its other keys act on files.
    cx.simulate_keystrokes("shift-g j d");
    assert_eq!(current(&filer, &cx), "a.txt");
    cx.simulate_keystrokes("y");
    #[allow(deprecated)]
    let copied = cx
        .update(|_, cx| cx.read_from_clipboard())
        .unwrap()
        .text()
        .unwrap();
    assert_eq!(copied.lines().count(), 1200);
    for (n, line) in copied.lines().enumerate() {
        assert_eq!(line.split_once("  ").unwrap().1, format!("line {n}"));
    }
    cx.simulate_keystrokes("q");
    assert_eq!(top(&cx), None);
}

#[gpui::test]
fn the_preview_empties_with_the_directory(cx: &mut TestAppContext) {
    let f = fixture();
    let (filer, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("w tab");
    cx.run_until_parked();
    assert_eq!(preview(&filer, &cx), None);
}

fn drag_first_row_to_the_right(modifiers: Modifiers, cx: &mut VisualTestContext) {
    let from = cx.debug_bounds("side-0").unwrap().origin + point(px(60.), px(42.));
    let to = cx.debug_bounds("side-1").unwrap().center();
    cx.simulate_mouse_down(from, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(from + point(px(20.), px(0.)), MouseButton::Left, modifiers);
    cx.simulate_mouse_move(to, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(to, MouseButton::Left, modifiers);
}

#[gpui::test]
fn dragging_copies_every_marked_file(cx: &mut TestAppContext) {
    let f = fixture();
    let (_, mut cx) = open(&f, cx);
    cx.simulate_keystrokes("space space");
    drag_first_row_to_the_right(Modifiers::default(), &mut cx);
    assert_eq!(names(&f.right), ["a.txt", "b.txt"]);
    assert_eq!(names(&f.left).len(), 3);
}

#[gpui::test]
fn dragging_with_shift_moves(cx: &mut TestAppContext) {
    let f = fixture();
    let (_, mut cx) = open(&f, cx);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    cx.simulate_modifiers_change(shift);
    drag_first_row_to_the_right(shift, &mut cx);
    assert_eq!(names(&f.right), ["a.txt"]);
    assert_eq!(names(&f.left), ["b.txt", "議事録.txt"]);
}
