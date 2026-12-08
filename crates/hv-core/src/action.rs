use crate::view_state::{FitMode, PageLayoutMode};

/// High-level user actions triggered by keyboard shortcuts, mouse gestures, or UI controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppAction {
    // Navigation
    NextImage,
    PrevImage,
    /// Single-page shift (+/-1) for fixing misaligned two-page spreads.
    ShiftPageForward,
    ShiftPageBackward,
    JumpForward(usize),
    JumpBackward(usize),
    FirstImage,
    LastImage,
    NextContainer,
    PrevContainer,

    // View, Layout & Zoom
    SetLayoutMode(PageLayoutMode),
    ToggleDoublePage,
    ToggleCoverSingle,
    SetFitMode(FitMode),
    ToggleLockZoom,
    ZoomIn,
    ZoomOut,
    ResetView,

    // Real-time GPU Transforms & Filtering
    RotateCW,
    RotateCCW,
    FlipHorizontal,
    FlipVertical,
    ToggleInvertColors,
    CycleFilterMode,
    ToggleAutoRotateExif,
    ToggleColorManagement,

    // Animation playback (Animated AVIF, GIF, WebP, APNG)
    ToggleAnimPlayPause,
    AnimNextFrame,
    AnimPrevFrame,

    // UI & Window
    ToggleUiHidden,
    ToggleFullscreen,
    ToggleExifOverlay,
    ToggleBrowser,
    /// Switches between Image Viewer and Text Viewer when the current archive contains both.
    SwitchMixedArchiveMode,
    /// Cycles ZIP archive filename encoding override (`Auto` -> `CP949` -> `CP437`).
    CycleArchiveFilenameEncoding,
    /// In an archive, opens/closes the internal image list picker; in folders toggles UI hidden.
    EnterKeyPressed,
    ToggleImageList,
    AddBookmark,
    ToggleBookmarksPanel,

    // File Operations
    OpenFileDialog,
    RevealInFinder,
    MoveToTrash,

    // Application
    CloseOrQuit,
    Quit,
}
