//! Explicit, standalone live `NSPasteboard` / PDFKit `copy:` verification entry point.
//!
//! This binary is intentionally an `example` (NOT a `tests/` target) so `cargo test --workspace`
//! — with or without `--ignored` / `--include-ignored` — never touches the shared macOS
//! `NSPasteboard.generalPasteboard`.
//!
//! Run ONLY inside a dedicated macOS VM or a separate dedicated test account's GUI login session:
//!
//! - Inside a dedicated macOS VM (`kern.hv_vmm_present == 1`):
//!   `KKULPIX_ISOLATED_PASTEBOARD_SESSION=1 cargo run -p hv-platform-macos --example pdf_pasteboard_verify --locked --offline -- --live-pasteboard`
//!
//! - Inside a separate dedicated macOS test account's GUI login session:
//!   `KKULPIX_ISOLATED_PASTEBOARD_SESSION=1 KKULPIX_ISOLATED_TEST_USER=<test-user> cargo run -p hv-platform-macos --example pdf_pasteboard_verify --locked --offline -- --live-pasteboard`

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("pdf_pasteboard_verify is only supported on macOS.");
    std::process::exit(2);
}

#[cfg(target_os = "macos")]
fn main() {
    mac_verify::run();
}

#[cfg(target_os = "macos")]
mod mac_verify {
    use hv_platform_macos::pdf::{
        NativePdfController, PdfCopyResult, PdfOpenOutcome, PdfTextLayerStatus,
        is_macos_main_thread, write_copy_restricted_pdf_for_test,
    };
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_foundation::NSString;
    use std::ffi::{c_char, c_int, c_void};
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *mut c_void,
            newlen: usize,
        ) -> c_int;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSessionCopyCurrentDictionary() -> *const AnyObject;
    }

    fn is_running_in_macos_vm() -> bool {
        let mut val: c_int = 0;
        let mut len = std::mem::size_of::<c_int>();
        let rc = unsafe {
            sysctlbyname(
                c"kern.hv_vmm_present".as_ptr(),
                (&mut val as *mut c_int).cast::<c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        rc == 0 && val == 1
    }

    fn current_os_user() -> String {
        std::process::Command::new("/usr/bin/id")
            .arg("-un")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| "unknown".to_string())
    }

    struct GuiSessionInfo {
        has_gui_session: bool,
        on_console: bool,
        session_user: Option<String>,
    }

    fn query_gui_session() -> GuiSessionInfo {
        let dict_ptr = unsafe { CGSessionCopyCurrentDictionary() };
        if dict_ptr.is_null() {
            return GuiSessionInfo {
                has_gui_session: false,
                on_console: false,
                session_user: None,
            };
        }
        let dict = unsafe { &*dict_ptr };
        let k_console = NSString::from_str("kCGSSessionOnConsoleKey");
        let k_user = NSString::from_str("kCGSSessionUserNameKey");

        let on_console = unsafe {
            let val: Option<Retained<AnyObject>> = msg_send![dict, objectForKey: &*k_console];
            val.is_some_and(|v| {
                let b: Bool = msg_send![&*v, boolValue];
                b.as_bool()
            })
        };
        let session_user = unsafe {
            let val: Option<Retained<NSString>> = msg_send![dict, objectForKey: &*k_user];
            val.map(|s| s.to_string())
        };
        unsafe {
            CFRelease(dict_ptr.cast::<c_void>());
        }
        GuiSessionInfo {
            has_gui_session: true,
            on_console,
            session_user,
        }
    }

    fn write_pasteboard_string(text: &str) -> Result<(), String> {
        let pb_cls = AnyClass::get(c"NSPasteboard")
            .ok_or_else(|| "NSPasteboard class is unavailable".to_string())?;
        let ns_type = NSString::from_str("public.utf8-plain-text");
        let ns_text = NSString::from_str(text);
        unsafe {
            let pb: Option<Retained<AnyObject>> = msg_send![pb_cls, generalPasteboard];
            let pb = pb.ok_or_else(|| {
                "NSPasteboard.generalPasteboard returned NULL (GUI pasteboard service unavailable)"
                    .to_string()
            })?;
            let _: isize = msg_send![&*pb, clearContents];
            let ok: Bool = msg_send![&*pb, setString: &*ns_text, forType: &*ns_type];
            if ok.as_bool() {
                Ok(())
            } else {
                Err("NSPasteboard setString:forType: failed".to_string())
            }
        }
    }

    fn read_pasteboard_string() -> Result<Option<String>, String> {
        let pb_cls = AnyClass::get(c"NSPasteboard")
            .ok_or_else(|| "NSPasteboard class is unavailable".to_string())?;
        let ns_type = NSString::from_str("public.utf8-plain-text");
        unsafe {
            let pb: Option<Retained<AnyObject>> = msg_send![pb_cls, generalPasteboard];
            let pb = pb.ok_or_else(|| {
                "NSPasteboard.generalPasteboard returned NULL (GUI pasteboard service unavailable)"
                    .to_string()
            })?;
            let text: Option<Retained<NSString>> = msg_send![&*pb, stringForType: &*ns_type];
            Ok(text.map(|t| t.to_string()))
        }
    }

    fn build_unicode_text_pdf(text: &str) -> Vec<u8> {
        let chars: Vec<char> = text.chars().collect();
        assert!(!chars.is_empty() && chars.len() <= 90);

        let mut bfchar_entries = String::new();
        let mut hex_glyphs = String::new();
        for (idx, ch) in chars.iter().enumerate() {
            let code = 0x21u8 + idx as u8;
            let cp = *ch as u32;
            assert!(cp <= 0xFFFF);
            bfchar_entries.push_str(&format!("<{code:02X}> <{cp:04X}>\n"));
            hex_glyphs.push_str(&format!("{code:02X}"));
        }

        let cmap = format!(
            "/CIDInit /ProcSet findresource begin\n\
             12 dict begin\n\
             begincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def\n\
             /CMapType 2 def\n\
             1 begincodespacerange\n\
             <21> <7E>\n\
             endcodespacerange\n\
             {} beginbfchar\n\
             {bfchar_entries}\
             endbfchar\n\
             endcmap\n\
             CMapName currentdict /CMap defineresource pop\n\
             end\n\
             end\n",
            chars.len()
        );
        let content_stream = format!("BT /F1 16 Tf 72 720 Td <{hex_glyphs}> Tj ET");

        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 6 0 R >>\nendobj\n".to_string(),
            "4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 5 0 R >>\nendobj\n".to_string(),
            format!(
                "5 0 obj\n<< /Length {} >>\nstream\n{cmap}endstream\nendobj\n",
                cmap.len()
            ),
            format!(
                "6 0 obj\n<< /Length {} >>\nstream\n{content_stream}\nendstream\nendobj\n",
                content_stream.len()
            ),
        ];

        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        for o in &objects {
            offs.push(buf.len());
            buf.extend_from_slice(o.as_bytes());
        }
        let xref = buf.len();
        buf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes(),
        );
        for off in &offs {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offs.len() + 1
            )
            .as_bytes(),
        );
        buf
    }

    fn build_scanned_no_text_pdf() -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
            "4 0 obj\n<< /Length 22 >>\nstream\n0.2 g 50 50 100 100 re f\nendstream\nendobj\n",
        ];
        let mut offs = Vec::new();
        for o in &objects {
            offs.push(buf.len());
            buf.extend_from_slice(o.as_bytes());
        }
        let xref = buf.len();
        buf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes(),
        );
        for off in &offs {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offs.len() + 1
            )
            .as_bytes(),
        );
        buf
    }

    fn check_isolation_preflight() -> Result<String, String> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if !args.iter().any(|a| a == "--live-pasteboard") {
            return Err(
                "실행 옵션 `--live-pasteboard`가 지정되지 않았습니다. 공용 클립보드를 보호하기 위해 검증을 중단합니다."
                    .to_string(),
            );
        }

        if MainThreadMarker::new().is_none() || !is_macos_main_thread() {
            return Err(
                "macOS 프로세스 메인 스레드가 아닙니다 (`MainThreadMarker::new()` 또는 `+[NSThread isMainThread]` 실패)."
                    .to_string(),
            );
        }

        let is_vm = is_running_in_macos_vm();
        let current_user = current_os_user();
        let gui = query_gui_session();
        let isolated_flag = std::env::var("KKULPIX_ISOLATED_PASTEBOARD_SESSION").ok();
        let isolated_test_user = std::env::var("KKULPIX_ISOLATED_TEST_USER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if isolated_flag.as_deref() != Some("1") {
            return Err(format!(
                "격리 환경 확인 실패: `KKULPIX_ISOLATED_PASTEBOARD_SESSION=1`이 설정되지 않았습니다 \
                 (kern.hv_vmm_present={}, user={current_user}, gui_session={}, on_console={}). \
                 전용 macOS VM 또는 별도 테스트 계정의 GUI 로그인 세션에서만 실행해 주세요.",
                if is_vm { 1 } else { 0 },
                gui.has_gui_session,
                gui.on_console
            ));
        }

        if !gui.has_gui_session {
            return Err(format!(
                "격리 환경 확인 실패: 활성 macOS GUI 로그인 세션이 감지되지 않았습니다 \
                 (CGSessionCopyCurrentDictionary == NULL, user={current_user})."
            ));
        }

        if is_vm {
            return Ok(format!(
                "macOS VM (kern.hv_vmm_present=1, user={current_user}, on_console={})",
                gui.on_console
            ));
        }

        match isolated_test_user {
            Some(ref expected_user) if expected_user == &current_user => {
                if let Some(ref session_u) = gui.session_user
                    && session_u != &current_user
                {
                    return Err(format!(
                        "격리 환경 확인 실패: 현재 프로세스 사용자({current_user})와 GUI 로그인 세션 사용자({session_u})가 일치하지 않습니다."
                    ));
                }
                Ok(format!(
                    "Dedicated macOS test account GUI session (user={current_user}, on_console={})",
                    gui.on_console
                ))
            }
            Some(expected_user) => Err(format!(
                "격리 환경 확인 실패: `KKULPIX_ISOLATED_TEST_USER={expected_user}`이지만 현재 사용자 계정은 `{current_user}`입니다."
            )),
            None => Err(format!(
                "격리 환경 확인 실패: 비-VM 물리 호스트(kern.hv_vmm_present=0, user={current_user})에서는 \
                 전용 테스트 계정 GUI 로그인 세션(`KKULPIX_ISOLATED_TEST_USER=<test-user>`)이 명시되지 않아 \
                 공용 클립보드 덮어쓰기를 방지하기 위해 중단합니다."
            )),
        }
    }

    pub fn run() {
        let code = match run_inner() {
            Ok(()) => ExitCode::SUCCESS,
            Err((exit_code, reason)) => {
                eprintln!("[pdf_pasteboard_verify] ABORTED (exit {exit_code}): {reason}");
                eprintln!(
                    "  VM 실행 예:       KKULPIX_ISOLATED_PASTEBOARD_SESSION=1 cargo run -p hv-platform-macos --example pdf_pasteboard_verify --locked --offline -- --live-pasteboard"
                );
                eprintln!(
                    "  테스트 계정 예:   KKULPIX_ISOLATED_PASTEBOARD_SESSION=1 KKULPIX_ISOLATED_TEST_USER=<test-user> cargo run -p hv-platform-macos --example pdf_pasteboard_verify --locked --offline -- --live-pasteboard"
                );
                ExitCode::from(exit_code)
            }
        };
        if code != ExitCode::SUCCESS {
            std::process::exit(if code == ExitCode::from(2) { 2 } else { 3 });
        }
    }

    fn run_inner() -> Result<(), (u8, String)> {
        let env_desc = check_isolation_preflight().map_err(|msg| (2u8, msg))?;
        println!("[pdf_pasteboard_verify] Isolation verified: {env_desc}");

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sentinel = format!("KKULPIX_ISOLATED_PB_SENTINEL_{nanos}");
        write_pasteboard_string(&sentinel).map_err(|e| (3u8, e))?;
        let readback = read_pasteboard_string().map_err(|e| (3u8, e))?;
        if readback.as_deref() != Some(sentinel.as_str()) {
            return Err((
                3u8,
                format!(
                    "클립보드 접근 확인 실패: 테스트 센티널 쓰기 후 읽기 불일치 (got={readback:?})"
                ),
            ));
        }

        let cjk_text = "한국어 日本語 中文";
        let cjk_path = std::env::temp_dir().join(format!("kkulpix_live_copy_cjk_{nanos}.pdf"));
        let scanned_path =
            std::env::temp_dir().join(format!("kkulpix_live_copy_scanned_{nanos}.pdf"));
        let restricted_path =
            std::env::temp_dir().join(format!("kkulpix_live_copy_restricted_{nanos}.pdf"));

        std::fs::write(&cjk_path, build_unicode_text_pdf(cjk_text))
            .map_err(|e| (3u8, format!("failed writing cjk pdf: {e}")))?;
        std::fs::write(&scanned_path, build_scanned_no_text_pdf())
            .map_err(|e| (3u8, format!("failed writing scanned pdf: {e}")))?;
        if !write_copy_restricted_pdf_for_test(&cjk_path, &restricted_path) {
            let _ = std::fs::remove_file(&cjk_path);
            let _ = std::fs::remove_file(&scanned_path);
            return Err((3u8, "failed generating copy-restricted PDF".to_string()));
        }

        let result = (|| -> Result<(), (u8, String)> {
            let mut ctrl =
                NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
                    .ok_or_else(|| (3u8, "failed to create NativePdfController".to_string()))?;
            ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0);
            ctrl.set_visible(true);

            // 1. Unselected normal CJK PDF -> NoSelection, sentinel preserved
            match ctrl.open_url(&cjk_path) {
                PdfOpenOutcome::Opened(info) => {
                    assert!(info.allows_copying);
                    assert_eq!(info.text_layer_status, PdfTextLayerStatus::ConfirmedPresent);
                }
                other => return Err((3u8, format!("expected Opened for CJK PDF, got {other:?}"))),
            }
            assert_eq!(ctrl.copy_selection(), PdfCopyResult::NoSelection);
            assert_eq!(
                read_pasteboard_string().map_err(|e| (3u8, e))?.as_deref(),
                Some(sentinel.as_str()),
                "unselected PDF modified pasteboard"
            );

            // 2. Select CJK text -> real PDFKit copy: -> pasteboard matches exact string
            let selected = ctrl
                .select_matching_text_for_test(cjk_text)
                .or_else(|| ctrl.select_all_text_for_test())
                .ok_or_else(|| (3u8, "CJK PDF text was not selectable".to_string()))?;
            assert_eq!(selected.trim(), cjk_text);
            assert_eq!(ctrl.copy_selection(), PdfCopyResult::Copied);
            let pasted = read_pasteboard_string().map_err(|e| (3u8, e))?;
            assert_eq!(
                pasted.as_deref().map(str::trim),
                Some(cjk_text),
                "pasted pasteboard string did not match selected CJK text"
            );

            // Reset sentinel and clear selection -> NoSelection, sentinel preserved
            write_pasteboard_string(&sentinel).map_err(|e| (3u8, e))?;
            ctrl.clear_selection_for_test();
            assert_eq!(ctrl.copy_selection(), PdfCopyResult::NoSelection);
            assert_eq!(
                read_pasteboard_string().map_err(|e| (3u8, e))?.as_deref(),
                Some(sentinel.as_str()),
                "cleared selection modified pasteboard"
            );

            // 3. Scanned PDF -> NoSelection before and after selectAll, sentinel preserved
            match ctrl.open_url(&scanned_path) {
                PdfOpenOutcome::Opened(info) => {
                    assert!(info.allows_copying);
                    assert_eq!(
                        info.text_layer_status,
                        PdfTextLayerStatus::ConfirmedAbsentAllPages
                    );
                }
                other => {
                    return Err((
                        3u8,
                        format!("expected Opened for scanned PDF, got {other:?}"),
                    ));
                }
            }
            assert_eq!(ctrl.copy_selection(), PdfCopyResult::NoSelection);
            let _ = ctrl.select_all_text_for_test();
            assert_eq!(ctrl.copy_selection(), PdfCopyResult::NoSelection);
            assert_eq!(
                read_pasteboard_string().map_err(|e| (3u8, e))?.as_deref(),
                Some(sentinel.as_str()),
                "scanned PDF modified pasteboard"
            );

            // 4. Copy-restricted PDF -> CopyingRestricted before and after selectAll, sentinel preserved
            match ctrl.open_url(&restricted_path) {
                PdfOpenOutcome::Opened(info) => {
                    assert!(!info.allows_copying);
                }
                other => {
                    return Err((
                        3u8,
                        format!("expected Opened for restricted PDF, got {other:?}"),
                    ));
                }
            }
            assert_eq!(ctrl.copy_selection(), PdfCopyResult::CopyingRestricted);
            let _ = ctrl.select_all_text_for_test();
            assert_eq!(ctrl.copy_selection(), PdfCopyResult::CopyingRestricted);
            assert_eq!(
                read_pasteboard_string().map_err(|e| (3u8, e))?.as_deref(),
                Some(sentinel.as_str()),
                "copy-restricted PDF modified pasteboard"
            );

            drop(ctrl);
            Ok(())
        })();

        let _ = std::fs::remove_file(&cjk_path);
        let _ = std::fs::remove_file(&scanned_path);
        let _ = std::fs::remove_file(&restricted_path);

        result?;
        println!(
            "[pdf_pasteboard_verify] PASS: CJK exact paste match (\"한국어 日本語 中文\") + unselected/scanned/restricted sentinel preserved."
        );
        Ok(())
    }
}
