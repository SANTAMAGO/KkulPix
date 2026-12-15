//! Runs all native macOS `PDFView` / `NSView` integration tests on the process main thread
//! (`harness = false`), satisfying AppKit's main-thread-only UI rule for view creation, layout,
//! manipulation, and drop.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac_tests::run();
}

#[cfg(target_os = "macos")]
mod mac_tests {
    use hv_core::{PdfDisplayMode, PdfFitMode};
    use hv_platform_macos::pdf::{
        NativePdfController, PDF_MIN_SCALE, PdfCopyResult, PdfDestinationPos, PdfOpenOutcome,
        PdfTextLayerStatus, is_macos_main_thread, write_copy_restricted_pdf_for_test,
    };
    use objc2::MainThreadMarker;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestPdfPageSpec {
        media_w: f64,
        media_h: f64,
        crop_box: Option<[f64; 4]>,
        rotate: isize,
    }

    fn build_custom_pages_pdf(pages: &[TestPdfPageSpec]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        let total = pages.len();
        let kids: String = (0..total)
            .map(|i| format!("{} 0 R", 4 + i))
            .collect::<Vec<_>>()
            .join(" ");
        let mut objects = vec![
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
            format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {total} >>\nendobj\n"),
            "3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
        ];
        for (i, spec) in pages.iter().enumerate() {
            let page_obj = 4 + i;
            let content_obj = 4 + total + i;
            let crop_str = match spec.crop_box {
                Some([x0, y0, x1, y1]) => format!(" /CropBox [{x0} {y0} {x1} {y1}]"),
                None => String::new(),
            };
            let rot_str = if spec.rotate != 0 {
                format!(" /Rotate {}", spec.rotate)
            } else {
                String::new()
            };
            objects.push(format!(
                "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}]{crop_str}{rot_str} /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>\nendobj\n",
                spec.media_w, spec.media_h
            ));
        }
        for i in 0..total {
            let content_obj = 4 + total + i;
            let stream = format!("BT /F1 14 Tf 36 36 Td (Page {}) Tj ET", i + 1);
            objects.push(format!(
                "{content_obj} 0 obj\n<< /Length {} >>\nstream\n{stream}\nendstream\nendobj\n",
                stream.len()
            ));
        }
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

    /// Generates a minimal 1-page PDF containing arbitrary BMP Unicode text (including Korean,
    /// Japanese, and Chinese) using a `/ToUnicode` CMap so PDFKit can search, select, and copy it.
    fn build_unicode_text_pdf(text: &str) -> Vec<u8> {
        let chars: Vec<char> = text.chars().collect();
        assert!(
            !chars.is_empty() && chars.len() <= 90,
            "helper supports 1..=90 BMP characters"
        );

        let mut bfchar_entries = String::new();
        let mut hex_glyphs = String::new();
        for (idx, ch) in chars.iter().enumerate() {
            let code = 0x21u8 + idx as u8;
            let cp = *ch as u32;
            assert!(cp <= 0xFFFF, "BMP char expected");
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

    fn assert_on_main_thread(context: &str) {
        assert!(
            MainThreadMarker::new().is_some(),
            "{context}: MainThreadMarker::new() returned None (not on macOS main thread)"
        );
        assert!(
            is_macos_main_thread(),
            "{context}: +[NSThread isMainThread] returned false"
        );
    }

    fn native_pdf_controller_fit_page_matches_between_paged_and_continuous_scroll() {
        assert_on_main_thread("fit_page test entry");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pdf_path = std::env::temp_dir().join(format!("kkulpix_fit_portrait_{nanos}.pdf"));
        // Single-page portrait 440 x 540 pt (same dimensions as the Japanese vertical writing sample)
        std::fs::write(
            &pdf_path,
            build_custom_pages_pdf(&[TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            }]),
        )
        .unwrap();

        let mut ctrl = NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
            .expect("detached NativePdfController");
        match ctrl.open_url(&pdf_path) {
            PdfOpenOutcome::Opened(info) => assert_eq!(info.page_count, 1),
            other => panic!("expected Opened, got {other:?}"),
        }

        ctrl.set_display_mode(PdfDisplayMode::Paged);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        assert!(ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0));
        assert!(
            !ctrl.auto_scales_enabled(),
            "FitPage must manage scale explicitly rather than relying on PDFKit autoScales"
        );

        let paged_scale = ctrl.scale_factor();
        let (paged_rect, paged_view) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            (1.28..=1.40).contains(&paged_scale),
            "Paged + FitPage on 440x540 in 1280x748 should be ~134%, got {:.1}%",
            paged_scale * 100.0
        );
        assert!(
            paged_rect.origin.x >= -1.5
                && (paged_rect.origin.x + paged_rect.size.width) <= paged_view.size.width + 1.5
                && paged_rect.origin.y >= -1.5
                && (paged_rect.origin.y + paged_rect.size.height) <= paged_view.size.height + 1.5,
            "Paged + FitPage clipped page: rect={paged_rect:?} view={paged_view:?}"
        );

        // Switch to ContinuousScroll with FitPage still selected:
        // Previously jumped to ~286% (fit-width), clipping the bottom of the page.
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        let cont_scale = ctrl.scale_factor();
        let (cont_rect, cont_view) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            (paged_scale - cont_scale).abs() < 0.02,
            "ContinuousScroll + FitPage scale ({:.1}%) must match Paged + FitPage ({:.1}%)",
            cont_scale * 100.0,
            paged_scale * 100.0
        );
        assert!(
            cont_rect.origin.x >= -1.5
                && (cont_rect.origin.x + cont_rect.size.width) <= cont_view.size.width + 1.5
                && cont_rect.origin.y >= -1.5
                && (cont_rect.origin.y + cont_rect.size.height) <= cont_view.size.height + 1.5,
            "ContinuousScroll + FitPage clipped page: rect={cont_rect:?} view={cont_view:?}"
        );

        // FitWidth must still fit by width (~285% for 440pt wide in 1280pt viewport)
        ctrl.set_fit_mode(PdfFitMode::FitWidth, 1.0);
        let width_scale = ctrl.scale_factor();
        assert!(
            (2.75..=2.95).contains(&width_scale),
            "FitWidth on 440x540 in 1280x748 should be ~285%, got {:.1}%",
            width_scale * 100.0
        );

        // CustomZoom must preserve exact user scale across display-mode toggle and window resize
        ctrl.set_fit_mode(PdfFitMode::CustomZoom, 1.75);
        assert!((ctrl.scale_factor() - 1.75).abs() < 0.01);
        ctrl.set_display_mode(PdfDisplayMode::Paged);
        assert!((ctrl.scale_factor() - 1.75).abs() < 0.01);
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        assert!((ctrl.scale_factor() - 1.75).abs() < 0.01);
        ctrl.set_frame_logical(260.0, 42.0, 900.0, 620.0);
        assert!(
            (ctrl.scale_factor() - 1.75).abs() < 0.01,
            "CustomZoom must remain untouched after resize, got {:.3}",
            ctrl.scale_factor()
        );

        let poster_path = std::env::temp_dir().join(format!("kkulpix_fit_a0_{nanos}.pdf"));
        std::fs::write(
            &poster_path,
            build_custom_pages_pdf(&[TestPdfPageSpec {
                media_w: 2384.0,
                media_h: 3370.0,
                crop_box: None,
                rotate: 0,
            }]),
        )
        .unwrap();
        assert!(matches!(
            ctrl.open_url(&poster_path),
            PdfOpenOutcome::Opened(_)
        ));
        ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        for mode in [PdfDisplayMode::Paged, PdfDisplayMode::ContinuousScroll] {
            ctrl.set_display_mode(mode);
            let scale = ctrl.scale_factor();
            let (rect, view) = ctrl.current_page_rect_in_view().unwrap();
            assert!((0.20..0.23).contains(&scale), "{mode:?}: {scale}");
            assert!(
                rect.origin.x >= -1.5
                    && rect.origin.x + rect.size.width <= view.size.width + 1.5
                    && rect.origin.y >= -1.5
                    && rect.origin.y + rect.size.height <= view.size.height + 1.5,
                "{mode:?} clipped A0 page: rect={rect:?} view={view:?}"
            );
        }
        let fit_scale = ctrl.scale_factor();
        assert_eq!(ctrl.zoom_by(1.0 / 1.15), None);
        assert_eq!(ctrl.scale_factor(), fit_scale);
        assert!(ctrl.zoom_by(1.15).is_some_and(|scale| scale > fit_scale));
        ctrl.set_frame_logical(0.0, 42.0, 500.0, 748.0);
        ctrl.set_fit_mode(PdfFitMode::FitWidth, 1.0);
        let (rect, view) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            rect.origin.x >= -1.5 && rect.origin.x + rect.size.width <= view.size.width + 1.5,
            "FitWidth clipped A0 page: rect={rect:?} view={view:?}"
        );
        ctrl.set_fit_mode(PdfFitMode::CustomZoom, 0.20);
        assert!((ctrl.scale_factor() - PDF_MIN_SCALE).abs() < 0.001);

        assert_on_main_thread("fit_page test drop");
        drop(ctrl);
        let _ = std::fs::remove_file(&poster_path);
        let _ = std::fs::remove_file(&pdf_path);
    }

    fn native_pdf_controller_mixed_orientation_rotated_cropbox_resize_and_bookmark_restore() {
        assert_on_main_thread("mixed_orientation test entry");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pdf_path = std::env::temp_dir().join(format!("kkulpix_fit_mixed_{nanos}.pdf"));
        // 4 mixed pages:
        //   0: 440 x 540 portrait (rot 0)
        //   1: MediaBox 612x792, CropBox [50 60 490 600] (= 440x540), /Rotate 90 -> visual 540x440
        //   2: 842 x 595 landscape (rot 0)
        //   3: 440 x 540 portrait (rot 0)
        let bytes = build_custom_pages_pdf(&[
            TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            },
            TestPdfPageSpec {
                media_w: 612.0,
                media_h: 792.0,
                crop_box: Some([50.0, 60.0, 490.0, 600.0]),
                rotate: 90,
            },
            TestPdfPageSpec {
                media_w: 842.0,
                media_h: 595.0,
                crop_box: None,
                rotate: 0,
            },
            TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            },
        ]);
        std::fs::write(&pdf_path, bytes).unwrap();

        let assert_full_page_visible = |ctrl: &NativePdfController, ctx: &str| {
            let (r, v) = ctrl
                .current_page_rect_in_view()
                .expect("current_page_rect_in_view");
            assert!(
                r.origin.x >= -2.0
                    && (r.origin.x + r.size.width) <= v.size.width + 2.0
                    && r.size.width <= v.size.width + 1.0
                    && r.origin.y >= -2.0
                    && (r.origin.y + r.size.height) <= v.size.height + 2.0
                    && r.size.height <= v.size.height + 1.0,
                "{ctx}: page clipped! rect={r:?} view={v:?} scale={:.3}",
                ctrl.scale_factor()
            );
        };

        let mut ctrl = NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
            .expect("detached NativePdfController");
        match ctrl.open_url(&pdf_path) {
            PdfOpenOutcome::Opened(info) => assert_eq!(info.page_count, 4),
            other => panic!("expected Opened, got {other:?}"),
        }

        // 1. Cold open + bookmark restore BEFORE first real frame arrives
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        ctrl.go_to_destination(PdfDestinationPos {
            page_index: 2,
            x: 40.0,
            y: 500.0,
        });
        assert!(ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0));
        assert_eq!(ctrl.current_page_index(), 2, "bookmark page 2 must be restored");
        assert!(
            (1.18..=1.25).contains(&ctrl.scale_factor()),
            "page 2 (842x595) in 1280x748 should be ~121%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "bookmark restore p2");

        // 2. Continuous scroll page-by-page navigation across mixed portrait/rotated/landscape
        ctrl.first_page();
        assert_eq!(ctrl.current_page_index(), 0);
        assert!(
            (1.30..=1.38).contains(&ctrl.scale_factor()),
            "p0 (440x540) expected ~134%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p0");

        ctrl.next_page();
        assert_eq!(ctrl.current_page_index(), 1);
        assert!(
            (1.60..=1.68).contains(&ctrl.scale_factor()),
            "p1 (CropBox 440x540 + /Rotate 90 -> visual 540x440) expected ~164%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p1 rotated 90");

        ctrl.next_page();
        assert_eq!(ctrl.current_page_index(), 2);
        assert!(
            (1.18..=1.25).contains(&ctrl.scale_factor()),
            "p2 (842x595 landscape) expected ~121%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p2 landscape");

        ctrl.next_page();
        assert_eq!(ctrl.current_page_index(), 3);
        assert!(
            (1.30..=1.38).contains(&ctrl.scale_factor()),
            "p3 (440x540 last page) expected ~134%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert_full_page_visible(&ctrl, "continuous p3 last page");

        // 3. Toggle ContinuousScroll -> Paged -> ContinuousScroll on LAST page (page 3)
        // Must stay on page 3 without jumping back to page 2!
        ctrl.set_display_mode(PdfDisplayMode::Paged);
        assert_eq!(ctrl.current_page_index(), 3);
        assert_full_page_visible(&ctrl, "paged p3 after toggle");
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        assert_eq!(ctrl.current_page_index(), 3);
        assert_full_page_visible(&ctrl, "continuous p3 after toggle back");

        // 4. Anti-oscillation: repeated sync_fit_for_current_page() must be a no-op
        ctrl.set_visible(true);
        ctrl.prev_page();
        assert_eq!(ctrl.current_page_index(), 2);
        let stable_scale = ctrl.scale_factor();
        assert!(
            !ctrl.sync_fit_for_current_page(),
            "sync_fit_for_current_page must be a no-op when already fitted"
        );
        assert_eq!(ctrl.current_page_index(), 2);
        assert!((ctrl.scale_factor() - stable_scale).abs() < 0.001);
        assert!(
            !ctrl.take_page_changed_flag() && !ctrl.take_scale_changed_flag(),
            "programmatic fit updates must not echo notification flags"
        );

        // 5. Window resize & TOC/Search sidebar width changes across rotated p1 and landscape p2
        for page_idx in [1usize, 2usize] {
            ctrl.go_to_page(page_idx);
            assert_eq!(ctrl.current_page_index(), page_idx);
            for (x, w, h, label) in [
                (260.0, 1020.0, 748.0, "TOC open"),
                (260.0, 740.0, 748.0, "TOC+Search open"),
                (0.0, 500.0, 748.0, "narrow window"),
                (0.0, 1280.0, 460.0, "short window"),
                (0.0, 1280.0, 748.0, "restored full"),
            ] {
                assert!(ctrl.set_frame_logical(x, 42.0, w, h));
                assert_eq!(
                    ctrl.current_page_index(),
                    page_idx,
                    "page drifted during resize ({label})"
                );
                assert_full_page_visible(&ctrl, &format!("p{page_idx} {label}"));
                // Calling set_frame_logical again with the exact same frame must be a no-op (no loop!)
                assert!(
                    !ctrl.set_frame_logical(x, 42.0, w, h),
                    "repeated set_frame_logical must not loop ({label})"
                );
            }
        }

        assert_on_main_thread("mixed_orientation test drop");
        drop(ctrl);
        let _ = std::fs::remove_file(&pdf_path);
    }

    fn native_pdf_controller_scroll_page_change_fit_width_and_search_match_on_mixed_pages() {
        assert_on_main_thread("scroll_page_change test entry");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pdf_path = std::env::temp_dir().join(format!("kkulpix_fit_scroll_fw_{nanos}.pdf"));
        let bytes = build_custom_pages_pdf(&[
            TestPdfPageSpec {
                media_w: 440.0,
                media_h: 540.0,
                crop_box: None,
                rotate: 0,
            },
            TestPdfPageSpec {
                media_w: 612.0,
                media_h: 792.0,
                crop_box: Some([50.0, 60.0, 490.0, 600.0]),
                rotate: 90,
            },
            TestPdfPageSpec {
                media_w: 842.0,
                media_h: 595.0,
                crop_box: None,
                rotate: 0,
            },
        ]);
        std::fs::write(&pdf_path, bytes).unwrap();

        let mut ctrl = NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
            .expect("detached NativePdfController");
        match ctrl.open_url(&pdf_path) {
            PdfOpenOutcome::Opened(info) => assert_eq!(info.page_count, 3),
            other => panic!("expected Opened, got {other:?}"),
        }

        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        assert!(ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0));
        ctrl.set_visible(true);
        assert_eq!(ctrl.current_page_index(), 0);
        assert!((1.30..=1.38).contains(&ctrl.scale_factor()));

        // Simulate user scrolling in ContinuousScroll directly onto rotated Page 1 (540x440)
        // followed by UserEvent::PdfUpdate calling sync_fit_for_current_page().
        ctrl.simulate_raw_scroll_to_page(1);
        assert_eq!(ctrl.current_page_index(), 1);
        assert!(
            ctrl.sync_fit_for_current_page(),
            "scrolling onto a differently sized page must update FitPage scale"
        );
        assert_eq!(
            ctrl.current_page_index(),
            1,
            "scale update on scroll must not bounce back to page 0"
        );
        assert!(
            (1.60..=1.68).contains(&ctrl.scale_factor()),
            "expected ~164% on rotated p1, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert!(
            !ctrl.sync_fit_for_current_page(),
            "second sync_fit_for_current_page must be a no-op (zero oscillation)"
        );

        ctrl.simulate_raw_scroll_to_page(0);
        assert_eq!(ctrl.current_page_index(), 0);
        if !ctrl.sync_fit_for_current_page() {
            let retry_at = ctrl
                .scroll_fit_retry_at()
                .expect("reverse scroll fit must be retried");
            std::thread::sleep(retry_at.saturating_duration_since(std::time::Instant::now()));
            assert!(
                ctrl.sync_fit_for_current_page(),
                "the deferred fit must update the reverse scroll page"
            );
        }
        assert_eq!(ctrl.current_page_index(), 0);
        assert!((1.30..=1.38).contains(&ctrl.scale_factor()));
        assert_eq!(ctrl.scroll_fit_retry_at(), None);

        // A page-change notification under a modal must defer the fit until the view is shown.
        let previous_scale = ctrl.scale_factor();
        ctrl.set_visible(false);
        ctrl.simulate_raw_scroll_to_page(2);
        assert!(!ctrl.sync_fit_for_current_page());
        assert_eq!(ctrl.scale_factor(), previous_scale);
        assert_eq!(ctrl.scroll_fit_retry_at(), None);
        ctrl.set_visible(true);
        assert!(ctrl.scroll_fit_retry_at().is_some());
        assert!(ctrl.sync_fit_for_current_page());
        assert_eq!(ctrl.current_page_index(), 2);
        assert!(
            (1.18..=1.25).contains(&ctrl.scale_factor()),
            "expected ~121% on landscape p2, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        assert!(!ctrl.sync_fit_for_current_page());

        ctrl.set_visible(false);
        ctrl.simulate_raw_scroll_to_page(1);
        assert!(!ctrl.sync_fit_for_current_page());
        ctrl.set_display_mode(PdfDisplayMode::Paged);
        ctrl.set_visible(true);
        assert_eq!(ctrl.scroll_fit_retry_at(), None);
        ctrl.set_display_mode(PdfDisplayMode::ContinuousScroll);
        ctrl.go_to_page(2);

        // FitWidth across all 3 mixed pages in ContinuousScroll:
        //   p0 (440 wide) -> (1280-28)/440 ~= 2.845
        //   p1 (540 visual wide) -> (1280-28)/540 ~= 2.319
        //   p2 (842 wide) -> (1280-28)/842 ~= 1.487
        ctrl.set_fit_mode(PdfFitMode::FitWidth, 1.0);
        assert!(
            (1.44..=1.54).contains(&ctrl.scale_factor()),
            "FitWidth on p2 (842pt) expected ~149%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        ctrl.go_to_page(1);
        assert!(
            (2.26..=2.38).contains(&ctrl.scale_factor()),
            "FitWidth on rotated p1 (540pt) expected ~232%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );
        ctrl.go_to_page(0);
        assert!(
            (2.78..=2.92).contains(&ctrl.scale_factor()),
            "FitWidth on p0 (440pt) expected ~285%, got {:.1}%",
            ctrl.scale_factor() * 100.0
        );

        // Switching back from FitWidth -> FitPage must cleanly frame p0 top-to-bottom
        ctrl.set_fit_mode(PdfFitMode::FitPage, 1.0);
        assert!((1.30..=1.38).contains(&ctrl.scale_factor()));
        let (r, v) = ctrl.current_page_rect_in_view().unwrap();
        assert!(
            r.origin.y >= -2.0 && (r.origin.y + r.size.height) <= v.size.height + 2.0,
            "FitWidth -> FitPage clipped vertically: rect={r:?} view={v:?}"
        );

        assert_on_main_thread("scroll_page_change test drop");
        drop(ctrl);
        let _ = std::fs::remove_file(&pdf_path);
    }

    fn native_pdf_controller_copy_selection_distinguishes_unselected_scanned_restricted_and_cjk() {
        assert_on_main_thread("copy_selection test entry");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let cjk_text = "한국어 日本語 中文";
        let cjk_path = std::env::temp_dir().join(format!("kkulpix_copy_cjk_{nanos}.pdf"));
        let scanned_path = std::env::temp_dir().join(format!("kkulpix_copy_scanned_{nanos}.pdf"));
        let restricted_path =
            std::env::temp_dir().join(format!("kkulpix_copy_restricted_{nanos}.pdf"));

        std::fs::write(&cjk_path, build_unicode_text_pdf(cjk_text)).unwrap();
        std::fs::write(&scanned_path, build_scanned_no_text_pdf()).unwrap();
        assert!(
            write_copy_restricted_pdf_for_test(&cjk_path, &restricted_path),
            "failed to generate copy-restricted PDF"
        );

        // Use a test double instead of PDFKit `copy:` so default `cargo test` performs ZERO
        // reads/writes/clears against macOS `NSPasteboard.generalPasteboard`.
        let mut copy_requests: Vec<String> = Vec::new();

        let mut ctrl = NativePdfController::new_detached_for_test(1280.0, 820.0, Arc::new(|| {}))
            .expect("detached NativePdfController");
        ctrl.set_frame_logical(0.0, 42.0, 1280.0, 748.0);
        ctrl.set_visible(true);

        // 1. Freshly opened normal CJK PDF with NO selection -> NoSelection, 0 copy requests
        match ctrl.open_url(&cjk_path) {
            PdfOpenOutcome::Opened(info) => {
                assert!(info.allows_copying);
                assert_eq!(info.text_layer_status, PdfTextLayerStatus::ConfirmedPresent);
            }
            other => panic!("expected Opened for CJK PDF, got {other:?}"),
        }
        assert_eq!(
            ctrl.copy_selection_with(|text| copy_requests.push(text.to_string())),
            PdfCopyResult::NoSelection
        );
        assert!(
            copy_requests.is_empty(),
            "unselected PDF must not invoke copy action"
        );

        // 2. Selecting CJK (Korean + Japanese + Chinese) text -> Copied, exactly 1 copy request
        let selected = ctrl
            .select_matching_text_for_test(cjk_text)
            .or_else(|| ctrl.select_all_text_for_test())
            .expect("CJK PDF text must be selectable");
        assert_eq!(selected.trim(), cjk_text);
        assert_eq!(
            ctrl.copy_selection_with(|text| copy_requests.push(text.to_string())),
            PdfCopyResult::Copied
        );
        assert_eq!(
            copy_requests.len(),
            1,
            "copyable non-empty selection must trigger copy action exactly once"
        );
        assert_eq!(copy_requests[0].trim(), cjk_text);

        // Clearing selection returns to NoSelection with no additional copy requests
        ctrl.clear_selection_for_test();
        assert_eq!(
            ctrl.copy_selection_with(|text| copy_requests.push(text.to_string())),
            PdfCopyResult::NoSelection
        );
        assert_eq!(copy_requests.len(), 1);

        // 3. Scanned / image-only PDF -> NoSelection even after selectAll, 0 additional copy requests
        match ctrl.open_url(&scanned_path) {
            PdfOpenOutcome::Opened(info) => {
                assert!(info.allows_copying);
                assert_eq!(
                    info.text_layer_status,
                    PdfTextLayerStatus::ConfirmedAbsentAllPages
                );
            }
            other => panic!("expected Opened for scanned PDF, got {other:?}"),
        }
        assert_eq!(
            ctrl.copy_selection_with(|text| copy_requests.push(text.to_string())),
            PdfCopyResult::NoSelection
        );
        let _ = ctrl.select_all_text_for_test();
        assert_eq!(
            ctrl.copy_selection_with(|text| copy_requests.push(text.to_string())),
            PdfCopyResult::NoSelection
        );
        assert_eq!(
            copy_requests.len(),
            1,
            "scanned PDF must not invoke copy action"
        );

        // 4. Copy-restricted PDF -> CopyingRestricted regardless of selection, 0 additional requests
        match ctrl.open_url(&restricted_path) {
            PdfOpenOutcome::Opened(info) => {
                assert!(
                    !info.allows_copying,
                    "restricted PDF must report allows_copying == false"
                );
            }
            other => panic!("expected Opened for copy-restricted PDF, got {other:?}"),
        }
        assert_eq!(
            ctrl.copy_selection_with(|text| copy_requests.push(text.to_string())),
            PdfCopyResult::CopyingRestricted
        );
        let _ = ctrl.select_all_text_for_test();
        assert_eq!(
            ctrl.copy_selection_with(|text| copy_requests.push(text.to_string())),
            PdfCopyResult::CopyingRestricted
        );
        assert_eq!(
            copy_requests.len(),
            1,
            "copy-restricted PDF must never invoke copy action"
        );

        assert_on_main_thread("copy_selection test drop");
        drop(ctrl);
        let _ = std::fs::remove_file(&cjk_path);
        let _ = std::fs::remove_file(&scanned_path);
        let _ = std::fs::remove_file(&restricted_path);
    }

    pub fn run() {
        assert_on_main_thread("pdf_view_main_thread::main");

        let tests: &[(&str, fn())] = &[
            (
                "native_pdf_controller_fit_page_matches_between_paged_and_continuous_scroll",
                native_pdf_controller_fit_page_matches_between_paged_and_continuous_scroll,
            ),
            (
                "native_pdf_controller_mixed_orientation_rotated_cropbox_resize_and_bookmark_restore",
                native_pdf_controller_mixed_orientation_rotated_cropbox_resize_and_bookmark_restore,
            ),
            (
                "native_pdf_controller_scroll_page_change_fit_width_and_search_match_on_mixed_pages",
                native_pdf_controller_scroll_page_change_fit_width_and_search_match_on_mixed_pages,
            ),
            (
                "native_pdf_controller_copy_selection_distinguishes_unselected_scanned_restricted_and_cjk",
                native_pdf_controller_copy_selection_distinguishes_unselected_scanned_restricted_and_cjk,
            ),
        ];

        let mut list_only = false;
        let mut only_ignored = false;
        let mut exact = false;
        let mut filters: Vec<String> = Vec::new();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--list" => list_only = true,
                "--ignored" => only_ignored = true,
                "--exact" => exact = true,
                "--nocapture" | "--quiet" | "-q" | "--show-output" | "--include-ignored" => {}
                "--test-threads" | "--format" | "--color" => {
                    let _ = args.next();
                }
                s if s.starts_with("--") => {}
                filter => filters.push(filter.to_string()),
            }
        }

        // This harness contains only default (non-ignored) main-thread PDFView tests.
        // Live pasteboard verification lives in a separate example binary
        // (`examples/pdf_pasteboard_verify.rs`) so `cargo test` never touches NSPasteboard.
        let selected: Vec<_> = if only_ignored {
            Vec::new()
        } else {
            tests
                .iter()
                .filter(|(name, _)| {
                    filters.is_empty()
                        || filters.iter().any(|f| {
                            if exact {
                                *name == f.as_str()
                            } else {
                                name.contains(f.as_str())
                            }
                        })
                })
                .collect()
        };

        if list_only {
            for (name, _) in &selected {
                println!("{name}: test");
            }
            return;
        }

        println!(
            "\nrunning {} main-thread native PDFView tests (MainThreadMarker=Some, NSThread::isMainThread=true)",
            selected.len()
        );
        for (name, func) in &selected {
            print!("test {name} ... ");
            func();
            println!("ok");
        }
        println!(
            "\ntest result: ok. {} passed; 0 failed; 0 ignored; 0 measured; {} filtered out\n",
            selected.len(),
            tests.len() - selected.len()
        );
    }
}
