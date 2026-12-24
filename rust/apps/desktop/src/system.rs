//! What the window asks of the system: copy a saved key, open a page in the browser.
//!
//! The rules (which name, which address, when the clipboard is emptied) live in
//! `cashpilot-desktop-app`, where they are tested without a desktop.

use std::sync::{Arc, Mutex, MutexGuard, mpsc};

use cashpilot_desktop_app::{
    ClipboardFailed, Copied, DesktopApp, LastCopy, NotCopied, SecretClipboard, SecretCopier,
    SecretName, check_link, i18n,
};
use cashpilot_desktop_services::catalog_view::shipped;
use cashpilot_desktop_winsetup::{DOCKER_DOWNLOAD_URL, VIRTUALIZATION_HELP_URL};
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::gui::{DesktopAppState, WINDOW, guide_links};

/// Only the main window has permissions. The commands of this file check its name again.
fn main_window(window: &WebviewWindow) -> Result<(), String> {
    (window.label() == WINDOW)
        .then_some(())
        .ok_or_else(|| "only the main window can ask for this".to_owned())
}

/// The clipboard of this computer. Every use runs on the UI thread, as GTK and Windows ask.
struct SystemClipboard {
    app: AppHandle,
    ui_thread: std::thread::ThreadId,
    /// Only work on the UI thread uses it for a copy or to empty the clipboard, and it holds
    /// it until the clipboard is done.
    last: Arc<Mutex<LastCopy<os::Held>>>,
}

impl SystemClipboard {
    /// `Err` when the event loop is gone. There is no time limit: a copy that is made after
    /// we gave up would never be emptied.
    fn on_ui<T: Send + 'static>(
        &self,
        work: impl FnOnce(&AppHandle) -> Result<T, ()> + Send + 'static,
    ) -> Result<T, ()> {
        // At exit the loop has ended, and this is the UI thread itself.
        if std::thread::current().id() == self.ui_thread {
            return work(&self.app);
        }
        let (tx, rx) = mpsc::channel();
        let app = self.app.clone();
        self.app
            .run_on_main_thread(move || {
                let _ = tx.send(work(&app));
            })
            .map_err(drop)?;
        rx.recv().map_err(drop)?
    }
}

fn lock<T>(last: &Mutex<LastCopy<T>>) -> MutexGuard<'_, LastCopy<T>> {
    last.lock().unwrap_or_else(|e| e.into_inner())
}

impl SecretClipboard for SystemClipboard {
    fn window_in_front(&self) -> bool {
        self.on_ui(|app| {
            app.get_webview_window(WINDOW)
                .map(|window| os::in_front(&window))
                .ok_or(())
        })
        .unwrap_or(false)
    }

    fn put(&self, text: &str) -> Result<(Copied, u64), NotCopied> {
        let (text, last) = (text.to_owned(), Arc::clone(&self.last));
        self.on_ui(move |app| {
            let window = app.get_webview_window(WINDOW).ok_or(())?;
            let copied = lock(&last).put(|| {
                let owner = &os::owner(&window).map_err(|()| NotCopied::Failed)?;
                os::put(&os::clipboard(), owner, &text, || os::in_front(&window))
            });
            Ok(copied)
        })
        .unwrap_or(Err(NotCopied::Failed))
    }

    fn empty(&self, copy: Option<u64>) -> Result<(), ClipboardFailed> {
        let last = Arc::clone(&self.last);
        self.on_ui(move |_| lock(&last).empty(copy, |held| os::empty(&os::clipboard(), held)))
            .map_err(|()| ClipboardFailed)
    }

    fn last_copy(&self) -> u64 {
        lock(&self.last).number()
    }
}

/// Build the copier. Call it on the UI thread.
pub fn copier(app: &AppHandle, desktop: Arc<DesktopApp>) -> Arc<SecretCopier> {
    let clipboard = SystemClipboard {
        app: app.clone(),
        ui_thread: std::thread::current().id(),
        last: Arc::default(),
    };
    Arc::new(SecretCopier::new(desktop, Arc::new(clipboard)))
}

/// Copy a saved key. The answer says only that it was copied.
#[tauri::command]
pub async fn copy_secret(
    name: SecretName,
    window: WebviewWindow,
    copier: State<'_, Arc<SecretCopier>>,
) -> Result<Copied, String> {
    main_window(&window)?;
    let copier = Arc::clone(&copier);
    let worker = Arc::clone(&copier);
    let (copied, number) = tauri::async_runtime::spawn_blocking(move || worker.copy(name))
        .await
        .map_err(|e| format!("copy task failed: {e}"))??;
    tauri::async_runtime::spawn(async move { copier.empty_later(number).await });
    Ok(copied)
}

/// Open the saved server address. The window cannot name another one.
#[tauri::command]
pub async fn open_my_server(
    window: WebviewWindow,
    app: State<'_, DesktopAppState>,
) -> Result<(), String> {
    main_window(&window)?;
    let url = app.0.my_server_link()?;
    open(window.app_handle(), url).await
}

/// Open one of the links Rust knows.
#[tauri::command]
pub async fn open_link(url: String, window: WebviewWindow) -> Result<(), String> {
    main_window(&window)?;
    let handle = window.app_handle();
    check_link(&locale(handle), &url, &links_sent(guide_links(handle)))?;
    open(handle, url).await
}

/// The links that Rust sent to the screens: of the Docker setup pages and of the services.
fn links_sent(guides: Vec<String>) -> Vec<String> {
    let mut links = guides;
    links.extend([DOCKER_DOWNLOAD_URL, VIRTUALIZATION_HELP_URL].map(str::to_owned));
    links.extend_from_slice(shipped().links());
    links
}

fn locale(app: &AppHandle) -> String {
    app.try_state::<DesktopAppState>()
        .and_then(|state| state.0.active_locale())
        .unwrap_or_else(i18n::current)
}

/// Give the system one checked address. No shell sees it.
async fn open(app: &AppHandle, url: String) -> Result<(), String> {
    let address = url.clone();
    #[cfg(target_os = "linux")]
    let opened = {
        let (tx, rx) = mpsc::channel();
        app.run_on_main_thread(move || {
            let _ = tx.send(os::open(&address));
        })
        .is_ok()
            && tauri::async_runtime::spawn_blocking(move || matches!(rx.recv(), Ok(Ok(()))))
                .await
                .unwrap_or(false)
    };
    #[cfg(not(target_os = "linux"))]
    let opened = tauri::async_runtime::spawn_blocking(move || os::open(&address).is_ok())
        .await
        .unwrap_or(false);
    if opened {
        return Ok(());
    }
    Err(i18n::t(
        &locale(app),
        "go.app.link.failed",
        &[("url", &url)],
    ))
}

#[cfg(target_os = "macos")]
mod os {
    use super::{Copied, NotCopied, WebviewWindow};
    use objc2::rc::Retained;
    use objc2_app_kit::{NSPasteboard, NSPasteboardContentsOptions, NSPasteboardTypeString};
    use objc2_foundation::NSString;

    /// The change count of our copy. Any later copy, by any program, raises it.
    pub type Held = isize;

    /// Clipboard histories leave out a copy that has this type (nspasteboard.org).
    const CONCEALED: &str = "org.nspasteboard.ConcealedType";

    pub fn clipboard() -> Retained<NSPasteboard> {
        NSPasteboard::generalPasteboard()
    }

    pub fn owner(_: &WebviewWindow) -> Result<(), ()> {
        Ok(())
    }

    pub fn in_front(window: &WebviewWindow) -> bool {
        window.is_focused().unwrap_or(false)
    }

    pub fn put(
        board: &NSPasteboard,
        _: &(),
        text: &str,
        in_front: impl FnOnce() -> bool,
    ) -> Result<(Copied, Held), NotCopied> {
        if !in_front() {
            return Err(NotCopied::NotInFront);
        }
        // This Mac only: the key does not go to the user's iPhone or iPad.
        let held =
            board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
        let marked = board.setString_forType(&NSString::new(), &NSString::from_str(CONCEALED));
        // SAFETY: a constant of AppKit.
        let plain = unsafe { NSPasteboardTypeString };
        if !board.setString_forType(&NSString::from_str(text), plain) {
            return Err(NotCopied::Failed);
        }
        let copied = if marked {
            Copied::Copied
        } else {
            Copied::CopiedNotMarked
        };
        Ok((copied, held))
    }

    /// macOS cannot look at the count and empty the pasteboard in one step. A copy that
    /// another program makes between these two calls is removed too.
    pub fn empty(board: &NSPasteboard, held: &Held) -> Result<(), ()> {
        if board.changeCount() == *held && board.clearContents() == *held {
            return Err(());
        }
        Ok(())
    }

    pub fn open(url: &str) -> Result<(), ()> {
        let status = std::process::Command::new("/usr/bin/open")
            .arg(url)
            .status();
        status.is_ok_and(|s| s.success()).then_some(()).ok_or(())
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod os {
    use super::{Copied, NotCopied, WebviewWindow};
    use std::ptr;
    use windows_sys::Win32::Foundation::{GlobalFree, HWND};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SW_SHOWNORMAL};

    /// A format only we write. Any other copy removes it, so while it is there the
    /// clipboard holds our key.
    pub const OURS: &str = "CashPilotClub.CopiedKey";
    /// Out of the clipboard history, out of the cloud, not for monitoring programs.
    pub const MARKS: [&str; 3] = [
        "ExcludeClipboardContentFromMonitorProcessing",
        "CanIncludeInClipboardHistory",
        "CanUploadToCloudClipboard",
    ];

    pub type Held = ();

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    pub fn format(name: &str) -> u32 {
        // SAFETY: the name ends with a zero.
        unsafe { RegisterClipboardFormatW(wide(name).as_ptr()) }
    }

    /// The open clipboard. It closes when this goes away.
    pub struct Open;

    impl Open {
        /// Another program can hold the clipboard for a moment, so this tries for 90 ms.
        pub fn new(owner: HWND) -> Result<Self, ()> {
            for attempt in 0..10 {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                // SAFETY: `owner` is a window of this process, or null.
                if unsafe { OpenClipboard(owner) } != 0 {
                    return Ok(Self);
                }
            }
            Err(())
        }

        fn clear(&self) -> Result<(), ()> {
            // SAFETY: the clipboard is open.
            (unsafe { EmptyClipboard() } != 0).then_some(()).ok_or(())
        }

        pub fn set(&self, format: u32, bytes: &[u8]) -> bool {
            if format == 0 {
                return false;
            }
            // SAFETY: the block is written within its size. The system owns it once
            // SetClipboardData took it; otherwise it is freed here.
            unsafe {
                let block = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                if block.is_null() {
                    return false;
                }
                let place = GlobalLock(block);
                if !place.is_null() {
                    ptr::copy_nonoverlapping(bytes.as_ptr(), place.cast(), bytes.len());
                    GlobalUnlock(block);
                    if !SetClipboardData(format, block).is_null() {
                        return true;
                    }
                }
                GlobalFree(block);
                false
            }
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: opened by `new`.
            unsafe { CloseClipboard() };
        }
    }

    pub fn clipboard() {}

    pub fn owner(window: &WebviewWindow) -> Result<HWND, ()> {
        window.hwnd().map(|hwnd| hwnd.0).map_err(drop)
    }

    /// The page has the keyboard focus, not our window, so the front window is asked for.
    pub fn in_front(window: &WebviewWindow) -> bool {
        // SAFETY: no arguments.
        owner(window).is_ok_and(|hwnd| hwnd == unsafe { GetForegroundWindow() })
    }

    pub fn put(
        _: &(),
        owner: &HWND,
        text: &str,
        in_front: impl FnOnce() -> bool,
    ) -> Result<(Copied, Held), NotCopied> {
        let open = Open::new(*owner).map_err(|()| NotCopied::Failed)?;
        // After the wait for the clipboard, and before anything in it changes.
        if !in_front() {
            return Err(NotCopied::NotInFront);
        }
        open.clear().map_err(|()| NotCopied::Failed)?;
        // For the last two marks a zero says no. The first one only has to be there.
        let marked = MARKS.map(|mark| open.set(format(mark), &0u32.to_ne_bytes()));
        let text: Vec<u8> = wide(text)
            .iter()
            .flat_map(|unit| unit.to_ne_bytes())
            .collect();
        // Without our own format the key could never be removed again.
        if !open.set(format(OURS), &[1]) || !open.set(CF_UNICODETEXT.into(), &text) {
            let _ = open.clear();
            return Err(NotCopied::Failed);
        }
        let copied = if marked == [true; 3] {
            Copied::Copied
        } else {
            Copied::CopiedNotMarked
        };
        Ok((copied, ()))
    }

    pub fn empty(_: &(), _: &Held) -> Result<(), ()> {
        empty_if(format(OURS))
    }

    /// `ours` is 0 when Windows did not give the number of our format. Then nobody can tell
    /// whose copy it is.
    pub fn empty_if(ours: u32) -> Result<(), ()> {
        if ours == 0 {
            return Err(());
        }
        let open = Open::new(ptr::null_mut())?;
        // SAFETY: only a number goes in.
        if unsafe { IsClipboardFormatAvailable(ours) } == 0 {
            return Ok(());
        }
        open.clear()
    }

    pub fn open(url: &str) -> Result<(), ()> {
        // The program that opens the address can need COM on this thread.
        let mode = COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE;
        // SAFETY: the first argument has to be null.
        let com = unsafe { CoInitializeEx(ptr::null(), mode as u32) };
        // SAFETY: both texts end with a zero and live until the call returns.
        let code = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                wide("open").as_ptr(),
                wide(url).as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if com >= 0 {
            // SAFETY: only after a start that succeeded, on the same thread.
            unsafe { CoUninitialize() };
        }
        (code as isize > 32).then_some(()).ok_or(())
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::{Copied, NotCopied, WebviewWindow};
    use gtk::gdk;
    use gtk::prelude::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Whether the clipboard is still ours. GTK drops our copy when another one replaces it.
    pub type Held = Arc<AtomicBool>;

    /// KDE leaves a copy with this type out of its clipboard history. GNOME and the other
    /// desktops have no such mark: there the key is copied all the same, and the answer
    /// says that a history can keep it.
    pub const KDE_MARK: &str = "x-kde-passwordManagerHint";

    pub fn clipboard() -> gtk::Clipboard {
        gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD)
    }

    pub fn owner(_: &WebviewWindow) -> Result<(), ()> {
        Ok(())
    }

    /// Not checked on Linux. Some window managers never report which window is active, and
    /// Copy would then fail for ever.
    pub fn in_front(_: &WebviewWindow) -> bool {
        true
    }

    struct Ours(Held);

    impl Drop for Ours {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }

    pub fn put(
        board: &gtk::Clipboard,
        _: &(),
        text: &str,
        in_front: impl FnOnce() -> bool,
    ) -> Result<(Copied, Held), NotCopied> {
        if !in_front() {
            return Err(NotCopied::NotInFront);
        }
        let plain = |name: &str| gtk::TargetEntry::new(name, gtk::TargetFlags::empty(), 0);
        let types = [
            plain("UTF8_STRING"),
            plain("text/plain;charset=utf-8"),
            plain("text/plain"),
            plain("STRING"),
            gtk::TargetEntry::new(KDE_MARK, gtk::TargetFlags::empty(), 1),
        ];
        let held: Held = Arc::new(AtomicBool::new(true));
        let ours = Ours(held.clone());
        let text = text.to_owned();
        let taken = board.set_with_data(&types, move |_, data, kind| {
            // The whole of `ours` moves in here and goes away with this closure.
            let _ = &ours;
            if kind == 1 {
                data.set(&data.target(), 8, b"secret");
            } else {
                data.set_text(&text);
            }
        });
        if !taken {
            return Err(NotCopied::Failed);
        }
        let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|names| {
            names
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("KDE"))
        });
        let copied = if kde {
            Copied::Copied
        } else {
            Copied::CopiedNotMarked
        };
        Ok((copied, held))
    }

    pub fn empty(board: &gtk::Clipboard, held: &Held) -> Result<(), ()> {
        if !held.load(Ordering::SeqCst) {
            return Ok(());
        }
        // GTK learns of another program's copy only when it handles its events. The X server
        // knows it at once, and there `clear` would remove that copy. Only a copy made
        // between this question and `clear` is still removed.
        let replaced = board.display().is_some_and(|display| {
            display.backend().is_x11()
                && gdk::selection_owner_get_for_display(&display, &gdk::SELECTION_CLIPBOARD)
                    .is_none()
        });
        if replaced {
            return Ok(());
        }
        board.clear();
        (!held.load(Ordering::SeqCst)).then_some(()).ok_or(())
    }

    pub fn open(url: &str) -> Result<(), ()> {
        gtk::show_uri_on_window(None::<&gtk::Window>, url, gdk::ffi::GDK_CURRENT_TIME as u32)
            .map_err(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider's link as the screens ask for it: `open_link` without the browser.
    fn ask(locale: &str, url: &str) -> Result<(), String> {
        check_link(locale, url, &links_sent(Vec::new()))
    }

    /// Every sign-up link of the older app, codes included, goes through `open_link`.
    #[test]
    fn every_sign_up_link_opens_and_a_changed_one_is_refused() {
        type Frozen =
            std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>;
        let frozen: Frozen =
            serde_json::from_str(include_str!("../../../../tests/desktop_referrals.json")).unwrap();
        let catalog = shipped().catalog();
        let refused = ask("en", "").unwrap_err();
        assert!(refused.contains("was not opened"), "{refused}");
        let mut opened = 0;
        for (slug, link) in &frozen {
            let Some(url) = link.get("signup_url") else {
                continue;
            };
            // A service that is no longer on offer is not in the record.
            if !catalog.get(slug).is_some_and(|service| service.visible()) {
                continue;
            }
            assert_eq!(ask("en", url), Ok(()), "{slug}: {url}");
            opened += 1;
            let mut other = vec![
                format!("{url}x"),
                format!("{url}&to=example"),
                format!("{url}@example.com"),
            ];
            if let Some(code) = link.get("code").filter(|code| url.contains(*code)) {
                other.push(url.replace(code.as_str(), "EXAMPLE"));
                other.push(url.replace(code.as_str(), ""));
            }
            for changed in other {
                assert_eq!(
                    ask("en", &changed).as_ref(),
                    Err(&refused),
                    "{slug}: {changed}"
                );
            }
        }
        assert!(opened > 55, "only {opened} links");
    }

    /// The addresses inside the texts of the services, in every language: each one is an
    /// address of the English text too, and opens from the record or is refused in words.
    #[test]
    fn an_address_in_a_service_text_opens_or_is_refused_in_words() {
        fn addresses(value: &serde_json::Value, found: &mut Vec<String>) {
            match value {
                serde_json::Value::Object(map) => map.values().for_each(|v| addresses(v, found)),
                serde_json::Value::Array(items) => items.iter().for_each(|v| addresses(v, found)),
                serde_json::Value::String(text) => {
                    for (at, _) in text.match_indices("http") {
                        let rest = &text[at..];
                        if rest.starts_with("http://") || rest.starts_with("https://") {
                            let end =
                                rest.find(|c: char| c.is_whitespace() || "\"'<>)".contains(c));
                            found.push(rest[..end.unwrap_or(rest.len())].to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        let read = |locale: &str| {
            let mut found = Vec::new();
            for service in shipped().services(locale).iter() {
                addresses(service, &mut found);
            }
            found
                .into_iter()
                .collect::<std::collections::BTreeSet<String>>()
        };
        let english = read("en");
        let links = links_sent(Vec::new());
        let (mut opened, mut refused) = (0, 0);
        for locale in cashpilot_desktop_services::catalog_view::LOCALES {
            let own = read(locale);
            let new: Vec<_> = own.difference(&english).collect();
            assert!(new.is_empty(), "{locale}: not in the English text: {new:?}");
            let words = check_link(locale, "", &links).unwrap_err();
            assert!(
                words.contains(' ') || !words.is_ascii(),
                "{locale}: {words}"
            );
            for url in &own {
                let answer = check_link(locale, url, &links);
                if links.contains(url) || answer.is_ok() {
                    assert_eq!(answer, Ok(()), "{locale}: {url}");
                    opened += 1;
                } else {
                    assert_eq!(answer.as_ref(), Err(&words), "{locale}: {url}");
                    refused += 1;
                }
            }
        }
        assert!(
            opened > 1000 && refused > 0,
            "{opened} open, {refused} are refused"
        );
    }

    /// The key is made at run time and stands for no real one.
    fn text() -> String {
        format!("example-{}", std::process::id())
    }

    /// A pasteboard of its own, so the test leaves the user's clipboard alone.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_copied_key_is_marked_and_removed_only_while_it_is_ours() {
        use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
        use objc2_foundation::NSString;
        let board = NSPasteboard::pasteboardWithUniqueName();
        // SAFETY: a constant of AppKit.
        let plain = unsafe { NSPasteboardTypeString };
        let content = || board.stringForType(plain).map(|s| s.to_string());

        let (copied, held) = os::put(&board, &(), &text(), || true).unwrap();
        assert_eq!((copied, content()), (Copied::Copied, Some(text())));
        let types: Vec<String> = board
            .types()
            .unwrap()
            .iter()
            .map(|t| t.to_string())
            .collect();
        assert!(
            types.iter().any(|t| t == "org.nspasteboard.ConcealedType"),
            "{types:?}"
        );
        assert_eq!(os::empty(&board, &held), Ok(()));
        assert_eq!(content(), None);

        let (_, held) = os::put(&board, &(), &text(), || true).unwrap();
        board.clearContents();
        board.setString_forType(&NSString::from_str("shopping list"), plain);
        assert_eq!(os::empty(&board, &held), Ok(()));
        assert_eq!(content().as_deref(), Some("shopping list"));

        // Our window is not in front any more: the key is not written, and what is there stays.
        let late = os::put(&board, &(), &text(), || false);
        assert!(matches!(late, Err(NotCopied::NotInFront)));
        assert_eq!(content().as_deref(), Some("shopping list"));
    }

    /// Windows has one clipboard per session, so this runs in CI only.
    #[cfg(target_os = "windows")]
    #[allow(unsafe_code)]
    #[test]
    fn a_copied_key_is_marked_and_removed_only_while_it_is_ours() {
        use windows_sys::Win32::System::DataExchange::{
            EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        };
        use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
        use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, HWND_MESSAGE};
        if std::env::var_os("CI").is_none() {
            eprintln!("skipped: it would replace the clipboard of the person at this PC");
            return;
        }
        let null = std::ptr::null_mut;
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: a plain window of a system class, for messages only.
        let window = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null(),
                null(),
                std::ptr::null(),
            )
        };
        assert!(!window.is_null());
        // SAFETY: only a number goes in.
        let has = |format: u32| unsafe { IsClipboardFormatAvailable(format) } != 0;

        assert_eq!(
            os::put(&(), &window, &text(), || true),
            Ok((Copied::Copied, ()))
        );
        for mark in os::MARKS.into_iter().chain([os::OURS]) {
            assert!(has(os::format(mark)), "{mark}");
        }
        {
            let _open = os::Open::new(null()).unwrap();
            // SAFETY: the clipboard is open, and its text ends with a zero.
            let (content, history) = unsafe {
                let block = GetClipboardData(CF_UNICODETEXT.into());
                let start = GlobalLock(block) as *const u16;
                let length = (0..).take_while(|&i| *start.add(i) != 0).count();
                let content = String::from_utf16_lossy(std::slice::from_raw_parts(start, length));
                GlobalUnlock(block);
                let block = GetClipboardData(os::format("CanIncludeInClipboardHistory"));
                let history = *(GlobalLock(block) as *const u32);
                GlobalUnlock(block);
                (content, history)
            };
            assert_eq!((content, history), (text(), 0));
        }
        // Without the number of our format nothing is removed, and that is an error.
        assert_eq!(os::empty_if(0), Err(()));
        assert!(has(CF_UNICODETEXT.into()));
        assert_eq!(os::empty(&(), &()), Ok(()));
        assert!(!has(CF_UNICODETEXT.into()) && !has(os::format(os::OURS)));

        // Another copy takes the place of ours: it stays.
        os::put(&(), &window, &text(), || true).unwrap();
        let other = os::format("CashPilotClub.TestOther");
        {
            let open = os::Open::new(window).unwrap();
            // SAFETY: the clipboard is open.
            unsafe { EmptyClipboard() };
            assert!(open.set(other, &[1]));
        }
        assert_eq!(os::empty(&(), &()), Ok(()));
        assert!(has(other), "the copy of another program was removed");

        // Our window is not in front any more: the key is not written, and what is there stays.
        let late = os::put(&(), &window, &text(), || false);
        assert_eq!(late, Err(NotCopied::NotInFront));
        assert!(has(other) && !has(CF_UNICODETEXT.into()));
    }

    /// Needs a display: `xvfb-run -a cargo test ... -- --ignored`, as CI runs it.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs a display"]
    fn a_copied_key_is_marked_and_removed_only_while_it_is_ours() {
        gtk::init().unwrap();
        let board = os::clipboard();
        let content = || board.wait_for_text().map(|s| s.to_string());

        let (_, held) = os::put(&board, &(), &text(), || true).unwrap();
        assert_eq!(content(), Some(text()));
        // Some programs ask only for the plain type.
        let plain = board
            .wait_for_contents(&gtk::gdk::Atom::intern("text/plain"))
            .expect("the plain text is there");
        assert_eq!(plain.data(), text().as_bytes());
        let mark = board
            .wait_for_contents(&gtk::gdk::Atom::intern(os::KDE_MARK))
            .expect("the mark is there");
        assert_eq!(mark.data(), b"secret");
        assert_eq!(os::empty(&board, &held), Ok(()));
        assert_eq!(content(), None);

        let (_, held) = os::put(&board, &(), &text(), || true).unwrap();
        board.set_text("shopping list");
        assert_eq!(os::empty(&board, &held), Ok(()));
        assert_eq!(content().as_deref(), Some("shopping list"));

        // Another program copies, here over a connection of its own, and GTK has not handled
        // that event yet: its copy stays. It goes past `gtk::Clipboard`, because GTK tells
        // its own copies of each other at once, whatever their connection.
        let (_, held) = os::put(&board, &(), &text(), || true).unwrap();
        let name = std::env::var("DISPLAY").expect("the test runs on an X server");
        let other = gtk::gdk::Display::open(&name).unwrap();
        let root = other.default_screen().root_window();
        let theirs = gtk::gdk::Window::new(root.as_ref(), &gtk::gdk::WindowAttr::default());
        let selection = gtk::gdk::SELECTION_CLIPBOARD;
        let now = gtk::gdk::ffi::GDK_CURRENT_TIME as u32;
        assert!(gtk::gdk::selection_owner_set_for_display(
            &other,
            Some(&theirs),
            &selection,
            now,
            false
        ));
        other.sync();
        assert!(
            held.load(std::sync::atomic::Ordering::SeqCst),
            "GTK knows it already"
        );
        assert_eq!(os::empty(&board, &held), Ok(()));
        board.display().unwrap().sync();
        assert!(
            gtk::gdk::selection_owner_get_for_display(&other, &selection).is_some(),
            "the copy of another program was removed"
        );
        board.set_text("shopping list");

        // Our window is not in front any more: the key is not written, and what is there stays.
        let late = os::put(&board, &(), &text(), || false);
        assert!(matches!(late, Err(NotCopied::NotInFront)));
        assert_eq!(content().as_deref(), Some("shopping list"));
    }
}
