use hv_core::{AppAction, FitMode, PageLayoutMode};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, ModifiersState, NamedKey};

/// Maps winit keyboard events + modifiers to Honeyview-compatible macOS actions.
pub fn map_key_event(event: &KeyEvent, mods: ModifiersState) -> Option<AppAction> {
    if event.state != ElementState::Pressed {
        return None;
    }

    let cmd = mods.super_key();
    let ctrl = mods.control_key();
    let shift = mods.shift_key();
    let alt = mods.alt_key();

    match &event.logical_key {
        Key::Named(named) => match named {
            // 1-page shift for misaligned spreads (`Shift + Left/Right`)
            NamedKey::ArrowRight if shift && !cmd && !ctrl => Some(AppAction::ShiftPageForward),
            NamedKey::ArrowLeft if shift && !cmd && !ctrl => Some(AppAction::ShiftPageBackward),

            // Navigation
            NamedKey::Space | NamedKey::ArrowRight | NamedKey::ArrowDown if !cmd && !ctrl => {
                Some(AppAction::NextImage)
            }
            NamedKey::PageDown if cmd => Some(AppAction::JumpForward(10)),
            NamedKey::PageDown => Some(AppAction::NextImage),

            NamedKey::Backspace if cmd => Some(AppAction::MoveToTrash),
            NamedKey::Delete if !cmd => Some(AppAction::MoveToTrash),
            NamedKey::Backspace | NamedKey::ArrowLeft | NamedKey::ArrowUp if !cmd && !ctrl => {
                Some(AppAction::PrevImage)
            }
            NamedKey::PageUp if cmd => Some(AppAction::JumpBackward(10)),
            NamedKey::PageUp => Some(AppAction::PrevImage),

            NamedKey::Home => Some(AppAction::FirstImage),
            NamedKey::End => Some(AppAction::LastImage),

            // UI, Bookmarks & Fullscreen
            NamedKey::Tab => Some(AppAction::ToggleExifOverlay),
            NamedKey::F3 => Some(AppAction::ToggleBookmarksPanel),
            NamedKey::Enter if cmd || alt => Some(AppAction::ToggleFullscreen),
            NamedKey::Enter => Some(AppAction::EnterKeyPressed),
            NamedKey::F11 => Some(AppAction::ToggleFullscreen),
            NamedKey::Escape => Some(AppAction::CloseOrQuit),
            _ => None,
        },
        Key::Character(s) => {
            let lower = s.to_ascii_lowercase();
            match lower.as_str() {
                // App / File shortcuts with Cmd
                "q" if cmd => Some(AppAction::Quit),
                "w" if cmd => Some(AppAction::CloseOrQuit),
                "o" if cmd => Some(AppAction::OpenFileDialog),
                "k" if cmd => Some(AppAction::ToggleLockZoom),
                "r" if cmd && shift => Some(AppAction::RevealInFinder),
                "r" if cmd => Some(AppAction::RotateCW),
                "l" if cmd => Some(AppAction::RotateCCW),
                "m" if cmd => Some(AppAction::FlipHorizontal),
                "f" if cmd && ctrl => Some(AppAction::ToggleFullscreen),
                "f" if cmd => Some(AppAction::FlipVertical),

                // Container navigation (`[` / `]`)
                "[" if !cmd => Some(AppAction::PrevContainer),
                "]" if !cmd => Some(AppAction::NextContainer),

                // Fit modes, Two-page & Webtoon modes (Honeyview/BandiView standard)
                "0" if !cmd => Some(AppAction::SetFitMode(FitMode::Original100)),
                "1" | "9" if !cmd => Some(AppAction::SetFitMode(FitMode::FitWindow)),
                "8" if !cmd => Some(AppAction::SetFitMode(FitMode::FitWidth)),
                "2" if !cmd => Some(AppAction::ToggleDoublePage),
                "3" if !cmd => Some(AppAction::SetLayoutMode(PageLayoutMode::Webtoon)),
                "7" if !cmd => Some(AppAction::SetLayoutMode(PageLayoutMode::DoubleLeftToRight)),
                "6" if !cmd => Some(AppAction::SetLayoutMode(PageLayoutMode::DoubleRightToLeft)),

                // Zoom
                "+" | "=" => Some(AppAction::ZoomIn),
                "-" | "_" => Some(AppAction::ZoomOut),

                // Animation playback (`P` play/pause, `,`/`.` step frame)
                "p" if !cmd => Some(AppAction::ToggleAnimPlayPause),
                "." if !cmd => Some(AppAction::AnimNextFrame),
                "," if !cmd => Some(AppAction::AnimPrevFrame),

                // Real-time GPU options, Bookmarks & Folder Browser
                "f" if !cmd && !ctrl => Some(AppAction::ToggleBrowser),
                "v" if !cmd && !ctrl => Some(AppAction::SwitchMixedArchiveMode),
                "b" if !cmd => Some(AppAction::AddBookmark),
                "h" if !cmd => Some(AppAction::ToggleUiHidden),
                "s" if !cmd => Some(AppAction::CycleFilterMode),
                "c" if !cmd => Some(AppAction::ToggleColorManagement),
                "i" if !cmd => Some(AppAction::ToggleInvertColors),
                "e" if !cmd => Some(AppAction::ToggleAutoRotateExif),
                _ => None,
            }
        }
        _ => None,
    }
}
