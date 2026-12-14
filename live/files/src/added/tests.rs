use super::*;
use std::io::Write;

/// A home folder of its own, with only the tools a test puts in it.
struct Sandbox {
    root: PathBuf,
    env: Env,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Writes through a shell: a file this process holds open for writing, even for a moment, can be
/// inherited by another test's child and then refuses to run (ETXTBSY).
fn script(path: &Path, text: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("infynitae-added-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["home/Downloads", "data", "bin", "state"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let env = Env {
            home: root.join("home"),
            data_home: root.join("data"),
            search_dirs: vec![root.join("bin")],
        };
        Self { root, env }
    }

    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.env.home.join("Downloads").join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    /// A stand-in for a runner: notes how it was called, then does `body`.
    fn tool(&self, name: &str, body: &str) {
        let log = self.root.join("state/calls");
        script(
            &self.root.join("bin").join(name),
            &format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\necho \"{name} $*\" >> '{}'\n{body}\n",
                log.display()
            ),
        );
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root.join("state/calls")).unwrap_or_default()
    }

    fn windows(&self, body: &str) {
        self.tool("infynitae-windows-run", body);
        self.tool("umu-run", "");
        self.tool("bwrap", "");
    }

    fn entry(&self, name: &str) -> String {
        fs::read_to_string(self.env.applications().join(name)).unwrap()
    }

    fn entries(&self) -> usize {
        self.env.records().len()
    }

    /// A type 2 AppImage in the ways Files uses one: an ELF program with the AppImage mark whose
    /// `--appimage-extract PATTERN` writes the matching files under squashfs-root.
    fn appimage(&self, name: &str, files: &[(&str, &str)], links: &[(&str, &str)]) -> PathBuf {
        let c = |s: &str| s.bytes().map(|b| format!("\\{b:03o}")).collect::<String>();
        let table = |items: &[(&str, &str)]| {
            items
                .iter()
                .map(|(a, b)| format!("{{\"{}\",\"{}\"}},", c(a), c(b)))
                .collect::<String>()
        };
        let source = format!(
            r#"#include <fnmatch.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
static const char *files[][2] = {{ {} {{0,0}} }};
static const char *links[][2] = {{ {} {{0,0}} }};
static void parents(char *p) {{
    for (char *s = strchr(p, '/'); s; s = strchr(s + 1, '/')) {{ *s = 0; mkdir(p, 0755); *s = '/'; }}
}}
int main(int argc, char **argv) {{
    char p[4096];
    if (argc != 3 || strcmp(argv[1], "--appimage-extract")) return 3;
    mkdir("squashfs-root", 0755);
    for (int i = 0; files[i][0]; i++) if (!fnmatch(argv[2], files[i][0], FNM_PATHNAME)) {{
        snprintf(p, sizeof p, "squashfs-root/%s", files[i][0]); parents(p);
        FILE *f = fopen(p, "w"); if (!f) return 4; fputs(files[i][1], f); fclose(f);
    }}
    for (int i = 0; links[i][0]; i++) if (!fnmatch(argv[2], links[i][0], FNM_PATHNAME)) {{
        snprintf(p, sizeof p, "squashfs-root/%s", links[i][0]); parents(p);
        if (symlink(links[i][1], p)) return 5;
    }}
    return 0;
}}
"#,
            table(files),
            table(links)
        );
        let c_file = self.root.join("state/runtime.c");
        let built = self.root.join("state/runtime");
        fs::write(&c_file, source).unwrap();
        let cc = Command::new("cc")
            .arg("-o")
            .arg(&built)
            .arg(&c_file)
            .status()
            .expect("a C compiler");
        assert!(cc.success());
        let path = self.env.home.join("Downloads").join(name);
        let mark = Command::new("/bin/sh")
            .args([
                "-c",
                "cp \"$0\" \"$1\" && printf 'AI\\002' | dd of=\"$1\" bs=1 seek=8 conv=notrunc \
                 status=none && chmod 644 \"$1\"",
            ])
            .arg(&built)
            .arg(&path)
            .status()
            .unwrap();
        assert!(mark.success());
        std::os::unix::fs::symlink("/usr/bin/bwrap", self.root.join("bin/bwrap"))
            .or_else(|e| match e.kind() {
                std::io::ErrorKind::AlreadyExists => Ok(()),
                _ => Err(e),
            })
            .unwrap();
        path
    }
}

fn sample_appimage(s: &Sandbox, name: &str) -> PathBuf {
    s.appimage(
        name,
        &[
            (
                "usr/share/applications/box.desktop",
                "[Desktop Entry]\nName=Paint Box\nIcon=box\nExec=box --secret %F\n\
                 Categories=Graphics;\nStartupWMClass=PaintBox\n[Desktop Action new]\nName=New\n",
            ),
            ("usr/share/icons/box.svg", "<svg/>"),
        ],
        &[
            ("box.desktop", "usr/share/applications/box.desktop"),
            ("box.svg", ".DirIcon"),
            (".DirIcon", "usr/share/icons/box.svg"),
        ],
    )
}

#[test]
fn appimage_gets_its_own_name_and_icon_and_stays_where_it_is() {
    let s = Sandbox::new("appimage");
    let file = sample_appimage(&s, "Box-1.0.AppImage");
    assert_eq!(kind_of(&file), Some(Kind::AppImage));
    let done = add(&s.env, &file, false).unwrap();
    assert_eq!(done.message, "Added Paint Box to apps");
    assert_eq!(done.file, file);
    let entry = s.entry("infynitae-added-box-1-0.desktop");
    let icon = s.env.icons().join("infynitae-added-box-1-0.svg");
    for line in [
        "Name=Paint Box".to_string(),
        format!("Exec=infynitae-files --run-added {}", file.display()),
        format!("Icon={}", icon.display()),
        "Categories=Graphics;".to_string(),
        "StartupWMClass=PaintBox".to_string(),
        format!("X-Infynitae-File={}", file.display()),
    ] {
        assert!(entry.lines().any(|l| l == line), "{line} not in {entry}");
    }
    assert!(!entry.contains("secret"));
    assert_eq!(fs::read_to_string(&icon).unwrap(), "<svg/>");
    assert_ne!(fs::metadata(&file).unwrap().permissions().mode() & 0o100, 0);

    // adding again keeps the one entry
    add(&s.env, &file, false).unwrap();
    assert_eq!(s.entries(), 1);

    assert_eq!(
        remove(&s.env, &file).unwrap().message,
        "Removed Box-1.0.AppImage from apps"
    );
    assert_eq!(s.entries(), 0);
    assert!(!icon.exists());
    assert!(file.exists());
}

#[test]
fn remove_takes_the_entries_the_program_wrote_for_itself() {
    // KeePassXC's AppImage writes org.keepassxc.KeePassXC.desktop on its first start
    let s = Sandbox::new("appimage-own-entry");
    let file = sample_appimage(&s, "Box.AppImage");
    add(&s.env, &file, false).unwrap();
    let apps = s.env.applications();
    let own = [
        (
            "org.box.desktop",
            format!("[Desktop Entry]\nName=Box\nExec={} %f\n", file.display()),
        ),
        (
            "box-quoted.desktop",
            format!("[Desktop Entry]\nExec=\"{}\"\n", file.display()),
        ),
        (
            "box-try.desktop",
            format!("[Desktop Entry]\nTryExec={}\nExec=box\n", file.display()),
        ),
    ];
    let others = [
        (
            "other.desktop",
            format!("[Desktop Entry]\nExec={}.old %f\n", file.display()),
        ),
        (
            "opener.desktop",
            format!("[Desktop Entry]\nExec=viewer {}\n", file.display()),
        ),
    ];
    for (name, text) in own.iter().chain(&others) {
        fs::write(apps.join(name), text).unwrap();
    }
    remove(&s.env, &file).unwrap();
    for (name, _) in &own {
        assert!(!apps.join(name).exists(), "{name} is left");
    }
    for (name, _) in &others {
        assert!(apps.join(name).exists(), "{name} is gone");
    }
}

#[test]
fn remove_takes_the_icon_the_program_wrote_unless_another_entry_names_it() {
    // KeePassXC's AppImage also writes icons/hicolor/256x256/apps/keepassxc.png
    let s = Sandbox::new("appimage-own-icon");
    let file = sample_appimage(&s, "Box.AppImage");
    add(&s.env, &file, false).unwrap();
    let apps = s.env.applications();
    let hicolor = s.env.data_home.join("icons/hicolor");
    let own = [
        hicolor.join("256x256/apps/box.png"),
        hicolor.join("scalable/apps/box.svg"),
    ];
    let shared = hicolor.join("256x256/apps/shared.png");
    let other = hicolor.join("256x256/apps/other.png");
    for icon in own.iter().chain([&shared, &other]) {
        fs::create_dir_all(icon.parent().unwrap()).unwrap();
        fs::write(icon, "icon").unwrap();
    }
    for (name, icon) in [
        ("org.box.desktop", "box"),
        ("org.box.tool.desktop", "shared"),
    ] {
        let text = format!("[Desktop Entry]\nIcon={icon}\nExec={} %f\n", file.display());
        fs::write(apps.join(name), text).unwrap();
    }
    fs::write(
        apps.join("other.desktop"),
        "[Desktop Entry]\nIcon=shared\nExec=other\n",
    )
    .unwrap();
    remove(&s.env, &file).unwrap();
    for icon in &own {
        assert!(!icon.exists(), "{} is left", icon.display());
    }
    assert!(shared.exists(), "an icon another entry names is gone");
    assert!(other.exists(), "an icon no removed entry names is gone");
}

#[test]
fn appimage_can_move_to_applications_and_never_over_another_file() {
    let s = Sandbox::new("appimage-move");
    let file = s.appimage("Tool.AppImage", &[], &[]);
    let target = s.env.home.join("Applications/Tool.AppImage");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "other").unwrap();
    let err = add(&s.env, &file, true).unwrap_err();
    assert!(err.ends_with("is already there"), "{err}");
    assert!(file.exists());
    assert_eq!(s.entries(), 0);

    fs::remove_file(&target).unwrap();
    let done = add(&s.env, &file, true).unwrap();
    assert_eq!(done.file, target);
    assert!(!file.exists() && target.exists());
    // nothing inside: the file's name and the generic icon
    let entry = s.entry("infynitae-added-tool.desktop");
    assert!(entry.contains("\nName=Tool\n"), "{entry}");
    assert!(entry.contains("\nIcon=application-x-executable\n"));
    assert!(entry.contains(&format!("--run-added {}\n", target.display())));
}

#[test]
fn appimage_links_out_of_the_image_are_not_followed() {
    let s = Sandbox::new("appimage-escape");
    let secret = s.file("secret", b"<private/>");
    let file = s.appimage(
        "Sly.AppImage",
        &[],
        &[(".DirIcon", secret.to_str().unwrap())],
    );
    add(&s.env, &file, false).unwrap();
    assert!(s
        .entry("infynitae-added-sly.desktop")
        .contains("\nIcon=application-x-executable\n"));
}

#[test]
fn an_old_appimage_runtime_is_known_by_the_library_it_loads() {
    let s = Sandbox::new("appimage-fuse");
    let old = s.file("old.AppImage", b"\x7fELF..\0libfuse.so.2\0..");
    let new = s.file("new.AppImage", b"\x7fELF..\0libfuse: \0..");
    assert!(appimage::needs_fuse2(&old));
    assert!(!appimage::needs_fuse2(&new));
    assert!(!appimage::needs_fuse2(&s.env.home.join("gone.AppImage")));
}

#[test]
fn only_a_type_2_appimage_is_run_to_be_read() {
    let s = Sandbox::new("appimage-fake");
    let ran = s.root.join("state/ran");
    let file = s.env.home.join("Downloads/fake.AppImage");
    script(&file, &format!("#!/bin/sh\ntouch '{}'\n", ran.display()));
    let err = add(&s.env, &file, false).unwrap_err();
    assert_eq!(err, "fake.AppImage is not a type 2 AppImage");
    assert!(!ran.exists());
}

#[test]
fn windows_program_is_named_by_its_version_info_and_gets_its_own_drive() {
    let s = Sandbox::new("exe");
    let pictures = [(2, 32, crate::icon::tests::dib32())];
    let resource = version::tests::version_resource(&[("ProductName", "Paint Box")]);
    let exe = crate::icon::tests::program_with(&pictures, Some(&resource));
    let file = s.file("paint box setup.EXE", &exe);
    assert!(!s.env.offers(Kind::Exe, &file), "no Windows runner yet");
    s.windows("");
    assert!(s.env.offers(Kind::Exe, &file));
    add(&s.env, &file, false).unwrap();
    let entry = s.entry("infynitae-added-paint-box-setup.desktop");
    assert!(entry.contains("\nName=Paint Box\n"), "{entry}");
    assert!(entry.contains(&format!(
        "\nExec=infynitae-windows-run --prefix infynitae-added-paint-box-setup \"{}\"\n",
        file.display()
    )));
    let icon = s.env.icons().join("infynitae-added-paint-box-setup.png");
    assert!(entry.contains(&format!("\nIcon={}\n", icon.display())));
    assert!(fs::read(icon).unwrap().starts_with(b"\x89PNG"));

    // nothing to read in it: the file's name, the generic icon
    let plain = s.file("Viewer.exe", b"MZ");
    add(&s.env, &plain, false).unwrap();
    let entry = s.entry("infynitae-added-viewer.desktop");
    assert!(entry.contains("\nName=Viewer\n"));
    assert!(entry.contains("\nIcon=application-x-executable\n"));
}

#[test]
fn windows_shortcut_is_offered_only_inside_its_drive_and_runs_there() {
    let s = Sandbox::new("lnk");
    s.windows("");
    let outside = s.file("a.lnk", b"L");
    assert!(!s.env.offers(Kind::Lnk, &outside));
    let dir = s.env.windows_prefixes().join("Game/drive_c/users");
    fs::create_dir_all(&dir).unwrap();
    let inside = dir.join("Play.lnk");
    fs::write(&inside, "L").unwrap();
    assert!(s.env.offers(Kind::Lnk, &inside));
    add(&s.env, &inside, false).unwrap();
    assert!(s
        .entry("infynitae-added-play.desktop")
        .contains("\nExec=infynitae-windows-run --prefix Game "));
}

#[test]
fn msi_runs_the_installer_and_remove_takes_its_shortcuts() {
    let s = Sandbox::new("msi");
    let shortcuts = s.env.windows_shortcuts();
    let file = s.file("Office.msi", b"msi");
    s.windows("");
    let err = add(&s.env, &file, false).unwrap_err();
    assert_eq!(
        err,
        "Office.msi finished without putting a program in the apps"
    );
    assert_eq!(s.entries(), 0);

    s.windows(&format!(
        "mkdir -p '{0}' && touch '{0}/infynitae-windows-'\"$2\"'_1.desktop'",
        shortcuts.display()
    ));
    add(&s.env, &file, false).unwrap();
    let made = shortcuts.join("infynitae-windows-infynitae-added-office_1.desktop");
    assert!(made.exists());
    assert!(s
        .entry("infynitae-added-office.desktop")
        .contains("\nNoDisplay=true\n"));
    remove(&s.env, &file).unwrap();
    assert!(!made.exists());
    assert_eq!(s.entries(), 0);
}

#[test]
fn msi_shortcuts_get_the_icon_of_their_program_and_remove_takes_it() {
    let s = Sandbox::new("msi-icon");
    let file = s.file("Tool.msi", b"msi");
    // what the installer leaves in the C: drive: the program and its Start menu shortcut
    let drive = s
        .env
        .windows_prefixes()
        .join("infynitae-added-tool/drive_c");
    let program = drive.join("Program Files/Tool");
    let menu = drive.join("ProgramData/Microsoft/Windows/Start Menu/Programs");
    fs::create_dir_all(&program).unwrap();
    fs::create_dir_all(&menu).unwrap();
    fs::write(
        program.join("tool.exe"),
        crate::icon::tests::program(&[(2, 32, crate::icon::tests::dib32())]),
    )
    .unwrap();
    let lnk = menu.join("Tool.lnk");
    fs::write(
        &lnk,
        crate::lnk::tests::wine_link("C:\\Program Files\\Tool\\tool.exe", "", "", ""),
    )
    .unwrap();
    // the entry infynitae-windows-run writes for it, with no icon
    let shortcuts = s.env.windows_shortcuts();
    let made = shortcuts.join("infynitae-windows-infynitae-added-tool_1.desktop");
    s.windows(&format!(
        "mkdir -p '{}' && printf '[Desktop Entry]\\nName=Tool\\nExec=\"/x/windows-run\" --prefix %s \"%s\"\\n' \"$2\" '{}' > '{}'",
        shortcuts.display(),
        lnk.display(),
        made.display()
    ));
    add(&s.env, &file, false).unwrap();
    let text = fs::read_to_string(&made).unwrap();
    let icon = field(&text, "Icon").expect("the shortcut's entry has an icon");
    assert!(
        fs::read(icon).unwrap().starts_with(b"\x89PNG"),
        "{icon} is not a PNG"
    );
    remove(&s.env, &file).unwrap();
    assert!(!made.exists());
    assert!(!Path::new(icon).exists(), "{icon} is left");
}

#[test]
fn remove_cleans_dedicated_windows_prefix_but_keeps_shared_drives() {
    let s = Sandbox::new("win-prefix-cleanup");
    s.windows("");

    // 1. Portable .exe with its own infynitae-added-* drive: remove deletes the prefix data
    let exe = s.file("Portable.exe", b"MZ");
    add(&s.env, &exe, false).unwrap();
    let own_pfx = s.env.windows_prefixes().join("infynitae-added-portable");
    fs::create_dir_all(own_pfx.join("drive_c/users/steamuser")).unwrap();
    fs::write(own_pfx.join("drive_c/users/steamuser/prefs.ini"), "x=1").unwrap();
    remove(&s.env, &exe).unwrap();
    assert!(!own_pfx.exists(), "dedicated prefix should be removed");
    let trashed = s.env.data_home.join("Trash/files/infynitae-added-portable");
    assert!(
        trashed.join("drive_c/users/steamuser/prefs.ini").is_file(),
        "what the program saved should be in the Trash"
    );
    assert!(exe.exists(), "original exe file stays");

    // 2. MSI with its own infynitae-added-* drive: remove deletes shortcuts, icon and prefix
    let msi = s.file("Setup.msi", b"msi");
    let shortcuts = s.env.windows_shortcuts();
    let msi_pfx = s.env.windows_prefixes().join("infynitae-added-setup");
    fs::create_dir_all(msi_pfx.join("drive_c/Program Files/Setup")).unwrap();
    s.windows(&format!(
        "mkdir -p '{0}' && touch '{0}/infynitae-windows-'\"$2\"'_1.desktop'",
        shortcuts.display()
    ));
    add(&s.env, &msi, false).unwrap();
    remove(&s.env, &msi).unwrap();
    assert!(!msi_pfx.exists(), "MSI prefix should be removed");
    assert!(msi.exists(), "original msi file stays");

    // 3. Shortcut inside a user's own drive ("Game"): remove never touches that drive
    let game_dir = s.env.windows_prefixes().join("Game/drive_c/users");
    fs::create_dir_all(&game_dir).unwrap();
    let lnk = game_dir.join("Play.lnk");
    fs::write(&lnk, "L").unwrap();
    add(&s.env, &lnk, false).unwrap();
    remove(&s.env, &lnk).unwrap();
    assert!(
        s.env.windows_prefixes().join("Game").exists(),
        "shared Game drive must not be deleted"
    );

    // 4. Another added record referencing the same infynitae-added-* prefix keeps it alive
    let msi2 = s.file("Suite.msi", b"msi");
    let suite_pfx = s.env.windows_prefixes().join("infynitae-added-suite");
    let suite_lnk = suite_pfx.join("drive_c/Extra.lnk");
    fs::create_dir_all(suite_lnk.parent().unwrap()).unwrap();
    fs::write(&suite_lnk, "L").unwrap();
    add(&s.env, &msi2, false).unwrap();
    add(&s.env, &suite_lnk, false).unwrap();
    remove(&s.env, &suite_lnk).unwrap();
    assert!(
        suite_pfx.exists(),
        "prefix referenced by another entry (and containing the file) must stay"
    );
    remove(&s.env, &msi2).unwrap();
    assert!(
        !suite_pfx.exists(),
        "prefix is deleted once the last entry referencing it is removed"
    );
}

#[test]
fn a_failing_runner_says_why_and_leaves_no_entry() {
    let s = Sandbox::new("fail");
    s.windows("echo 'first' >&2; echo 'no Proton found' >&2; exit 1");
    let file = s.file("a.msi", b"msi");
    assert_eq!(add(&s.env, &file, false).unwrap_err(), "no Proton found");
    assert_eq!(s.entries(), 0);
}

#[test]
fn a_cancelled_installer_leaves_no_drive_but_an_older_one_stays() {
    let s = Sandbox::new("msi-cancel");
    let file = s.file("Tool.msi", b"msi");
    let drive = s.env.windows_prefixes().join("infynitae-added-tool");
    s.windows(&format!(
        "mkdir -p '{}/drive_c'; echo cancelled >&2; exit 66",
        drive.display()
    ));
    assert_eq!(add(&s.env, &file, false).unwrap_err(), "cancelled");
    assert!(!drive.exists());
    assert!(s
        .env
        .data_home
        .join("Trash/files/infynitae-added-tool")
        .exists());

    fs::create_dir_all(&drive).unwrap();
    assert_eq!(add(&s.env, &file, false).unwrap_err(), "cancelled");
    assert!(drive.exists());
}

#[test]
fn an_installer_that_asks_for_a_restart_counts_as_installed_in_a_new_drive() {
    let s = Sandbox::new("msi-restart");
    let file = s.file("Tool.msi", b"msi");
    let drive = s.env.windows_prefixes().join("infynitae-added-tool");
    // 194 is what is left of Windows' 3010 in a Unix exit status
    s.windows(&format!(
        "mkdir -p '{0}/drive_c' '{1}' && touch '{1}/infynitae-windows-'\"$2\"'_1.desktop'; echo restart >&2; exit 194",
        drive.display(),
        s.env.windows_shortcuts().display()
    ));
    add(&s.env, &file, false).unwrap();
    assert_eq!(add(&s.env, &file, false).unwrap_err(), "restart");
}

#[test]
fn apk_is_installed_and_removed_through_android() {
    let s = Sandbox::new("apk");
    let file = s.file("app.apk", b"PK");
    assert!(!s.env.offers(Kind::Apk, &file));
    let runner = |remove: &str| {
        s.tool(
            "infynitae-android-run",
            &format!("case $1 in --record) echo org.example.paint > \"$2\" ;; --remove) {remove} ;; esac"),
        )
    };
    runner("");
    s.tool("waydroid", "");
    assert!(s.env.offers(Kind::Apk, &file));
    add(&s.env, &file, false).unwrap();
    let entry = s.entry("infynitae-added-app.desktop");
    assert!(entry.contains("\nNoDisplay=true\n"));
    assert!(entry.contains("\nX-Infynitae-Package=org.example.paint\n"));

    // Waydroid's own `app remove` exits 0 when Android refused: the runner checks, Files keeps
    // the entry and says why
    runner("echo 'Android did not remove org.example.paint' >&2; exit 1");
    assert_eq!(
        remove(&s.env, &file).unwrap_err(),
        "Android did not remove org.example.paint"
    );
    assert_eq!(s.entries(), 1);

    runner("");
    remove(&s.env, &file).unwrap();
    assert!(s
        .calls()
        .contains("infynitae-android-run --remove org.example.paint\n"));
    assert!(!s.calls().contains("waydroid app remove"));
    assert_eq!(s.entries(), 0);

    // an update: Android names no new package
    s.tool("infynitae-android-run", ": > \"$2\"");
    let done = add(&s.env, &file, false).unwrap();
    assert!(done.message.contains("remove it there"), "{}", done.message);
    assert_eq!(s.entries(), 0);
}

#[test]
fn flatpak_files_install_for_the_user_and_uninstall() {
    let s = Sandbox::new("flatpak");
    let apps = s.root.join("state/apps");
    s.tool(
        "flatpak",
        &format!(
            "case $1 in list) cat '{0}' 2>/dev/null; true ;; \
             install) echo org.example.Bundle >> '{0}' ;; esac",
            apps.display()
        ),
    );
    let bundle = s.file("b.flatpak", b"flatpak");
    add(&s.env, &bundle, false).unwrap();
    assert!(s
        .entry("infynitae-added-b.desktop")
        .contains("\nX-Infynitae-Flatpak=org.example.Bundle\n"));
    assert!(s.calls().contains(&format!(
        "flatpak install --user --assumeyes --noninteractive --bundle {}\n",
        bundle.display()
    )));
    remove(&s.env, &bundle).unwrap();
    assert!(s
        .calls()
        .contains("flatpak uninstall --user --assumeyes --noninteractive org.example.Bundle\n"));
    // flatpak's own uninstall takes a runtime only once it is end-of-life
    assert!(s
        .calls()
        .contains("flatpak uninstall --user --unused --assumeyes --noninteractive\n"));

    let named = s.file(
        "r.flatpakref",
        b"[Flatpak Ref]\nName=org.example.Ref\nUrl=https://example.org/repo\n",
    );
    add(&s.env, &named, false).unwrap();
    assert!(s.calls().contains("--noninteractive --from "));
    assert!(s
        .entry("infynitae-added-r.desktop")
        .contains("\nX-Infynitae-Flatpak=org.example.Ref\n"));

    let option = s.file("o.flatpakref", b"[Flatpak Ref]\nName=--system\n");
    assert_eq!(
        add(&s.env, &option, false).unwrap_err(),
        "o.flatpakref names no application"
    );
}

#[test]
fn executables_and_scripts_are_added_as_they_are() {
    let s = Sandbox::new("program");
    let run = s.env.home.join("Downloads/my tool.sh");
    script(&run, "#!/bin/sh\n");
    assert_eq!(kind_of(&run), Some(Kind::Program { script: true }));
    add(&s.env, &run, false).unwrap();
    let entry = s.entry("infynitae-added-my-tool.desktop");
    assert!(entry.contains(&format!("\nExec=\"{}\"\n", run.display())));
    assert!(entry.contains("\nTerminal=true\n"));

    let elf = s.file("game", b"\x7fELF\x02\x01\x01\0\0\0\0\0");
    assert_eq!(kind_of(&elf), None, "no exec bit");
    make_executable(&elf).unwrap();
    assert_eq!(kind_of(&elf), Some(Kind::Program { script: false }));
    add(&s.env, &elf, false).unwrap();
    assert!(!s.entry("infynitae-added-game.desktop").contains("Terminal"));

    // executable by its mode only, as on a disk without Unix permissions
    let text = s.file("notes.txt", b"hello");
    make_executable(&text).unwrap();
    assert_eq!(kind_of(&text), None);

    let odd = s.env.home.join("Downloads/a$b.sh");
    script(&odd, "#!/bin/sh\n");
    assert!(add(&s.env, &odd, false).unwrap_err().starts_with("Rename"));
}

#[test]
fn two_files_with_one_name_get_two_entries() {
    let s = Sandbox::new("twice");
    let a = s.env.home.join("Downloads/run.sh");
    let b = s.env.home.join("run.sh");
    script(&a, "#!/bin/sh\n");
    script(&b, "#!/bin/sh\n");
    add(&s.env, &a, false).unwrap();
    add(&s.env, &b, false).unwrap();
    assert!(s
        .entry("infynitae-added-run-2.desktop")
        .contains(&format!("\nExec={}\n", b.display())));
    remove(&s.env, &a).unwrap();
    assert!(s.env.is_added(&b));
}

#[test]
fn entries_follow_moves_and_go_with_permanent_deletes() {
    let s = Sandbox::new("follow");
    let dir = s.env.home.join("Downloads/tools");
    fs::create_dir_all(&dir).unwrap();
    let old = dir.join("go.sh");
    script(&old, "#!/bin/sh\n");
    add(&s.env, &old, false).unwrap();

    // a folder holding the file moves
    let moved = s.env.home.join("Kept tools");
    fs::rename(&dir, &moved).unwrap();
    follow(&s.env, &dir, &moved).unwrap();
    let new = moved.join("go.sh");
    let entry = s.entry("infynitae-added-go.desktop");
    assert!(
        entry.contains(&format!("\nExec=\"{}\"\n", new.display())),
        "{entry}"
    );
    assert!(entry.contains(&format!("\nX-Infynitae-File={}\n", new.display())));

    // nothing moved: nothing changes
    follow(&s.env, &new, &old).unwrap();
    assert!(s.env.is_added(&new));

    // gone for now (trash, unplugged disk): the record stays, the launcher hides it
    let away = s.env.home.join("away");
    fs::rename(&new, &away).unwrap();
    forget_deleted(&s.env, &[s.env.home.join("other")]).unwrap();
    assert_eq!(s.entries(), 1);
    forget_deleted(&s.env, &[moved]).unwrap();
    assert_eq!(s.entries(), 0);
}

#[test]
fn a_windows_program_is_asked_about_once() {
    let s = Sandbox::new("asked");
    let file = s.file("a.exe", b"MZ");
    assert!(
        !should_ask(&s.env, &file).unwrap(),
        "nothing to run it with"
    );
    s.windows("");
    assert!(should_ask(&s.env, &file).unwrap());
    remember_asked(&s.env, &file).unwrap();
    assert!(!should_ask(&s.env, &file).unwrap());
    let other = s.file("b.exe", b"MZ");
    assert!(should_ask(&s.env, &other).unwrap());
    add(&s.env, &other, false).unwrap();
    assert!(!should_ask(&s.env, &other).unwrap());
}

#[test]
fn a_new_version_without_the_exec_bit_gets_it_back() {
    let s = Sandbox::new("bit");
    let file = s.file("a.AppImage", b"\x7fELF");
    make_executable(&file).unwrap();
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o100,
        0o100
    );
    let gone = s.env.home.join("gone.AppImage");
    assert!(run_added(&gone, &[]).starts_with("Cannot open gone.AppImage"));
}
