<div align="center">

# HoneyView for macOS

**Apple Silicon macOS向けの超高速 Rust ネイティブ画像・コミック（アーカイブ）ビューア**

[English](README.md) | [한국어](README.ko.md) | [日本語](README.ja.md)

</div>

---

Windows で親しまれている高速画像ビューア **Honeyview** の操作感と主要機能を、macOS Apple Silicon 環境向けに **Rust + Metal GPU (`wgpu`) + `winit` + `egui` + `objc2`** でネイティブ実装した画像・書庫ビューアです。

## 主な機能

- **Apple Silicon 最適化の超高速デコード＆先読み**
  - `zune-jpeg`（ARM64 NEON SIMD）高速パス＋マルチスレッド `N±4` 優先度バックグラウンド先読み＋RAM LRU キャッシュ＋Metal VRAM テクスチャ LRU キャッシュ（最大8枚）により、ほぼゼロ遅延でページ送りできます。
  - カスタム Metal/WGSL シェーダで **`Nearest` / `Bilinear` / `Bicubic` / `Lanczos3`** リサンプリング、EXIF 自動回転、手動回転・反転、色反転、ガンマ補正を 120Hz でリアルタイム描画します。
  - イベント駆動のオンデマンド再描画（`ControlFlow::Wait`）により待機時の CPU・バッテリー消費を最小限に抑えます。
- **アーカイブ無解凍ダイレクト閲覧**
  - **ZIP / CBZ**、**RAR / CBR**（RAR4 & RAR5）、**7Z / CB7**、**TAR / CBT** 書庫をディスクへ展開せずメモリ上で直接デコードし、自然順（`1.jpg → 2.jpg → 10.jpg`）で閲覧できます（`__MACOSX` や `._*` を自動除外）。
  - 書庫閲覧中に **`Enter`** キーを押すと**書庫内画像リスト**が開き、検索や矢印キーで任意のページへ即座にジャンプできます。
  - **`[` / `]`** キーで同一ディレクトリ内の前後のフォルダまたは書庫へそのまま移動できます。
- **スマート見開き表示（漫画・コミック対応）**
  - **左→右（`7`）**、**右→左／日本式漫画（`6`）**、**1ページ／見開き切替（`2`）** に対応。
  - 左右ページの高さ自動正規化、**横長見開き画像の自動単独表示**、**表紙単独表示（`Cover`）**、ページずれ補正用の **±1ページシフト（`Shift + ← / →`）** を搭載。
  - 見開き設定（`1P` / `2P L→R` / `2P R→L`）および `Cover` 設定は自動保存され、次回起動時や別ファイルを開いた際にも保持されます。
- **高コントラスト・ダーク内蔵ファイルマネージャ（`F`）**
  - 非同期サムネイル付き **グリッド（Grid）**／**リスト（List）** 表示（ZIP/CBZ の表紙サムネイル対応）、クリック可能なパンくずパスバー、クイック移動サイドバー（`Downloads`, `Pictures`, `Desktop`, `Home`）、インクリメンタルフィルタ、並び替え（名前／更新日／サイズ）に対応。
  - **macOS ゴミ箱へ移動（`Delete` / `Cmd+⌫`）**、**名前変更（`F2`）**、**Finder で表示（`Shift+Cmd+R`）**、右クリックメニューをブラウザ内で完結できます。
- **ブックマーク・自動レジューム・ウィンドウサイズ記憶**
  - アプリ終了時やフォルダ／書庫切替時に**最後に閲覧していた位置を自動でブックマーク保存**し、書庫を再オープンした際に前回のページから自動で再開します。
  - **`B`** キーで手動ブックマーク登録、**`F3`** キーで **ブックマーク＆履歴パネル** を開いてワンクリックで再開できます。
  - ウィンドウサイズを Retina 論理ピクセル単位で自動保存し、次回起動時に同じサイズで復元します。
- **EXIF ＆ GPS オーバーレイ（`Tab`）**
  - カメラ機種、レンズ、シャッター速度、絞り値、ISO、焦点距離、撮影日時、デコード時間を表示。GPS 座標をクリックすると **Apple Maps** で直接位置を開けます。

## 対応フォーマット

| カテゴリ | 対応拡張子 |
|---|---|
| **画像** | JPEG (`.jpg`, `.jpeg`, `.jpe`, `.jfif`), PNG, WebP, GIF, BMP, TIFF, TGA, ICO, PNM/PBM/PGM/PPM, QOI, DDS |
| **アーカイブ（無解凍）** | ZIP, CBZ, RAR, CBR, 7Z, CB7, TAR, CBT |

## インストール方法

### 方法 1: macOS `.dmg` インストーラを使用（推奨）

1. DMG インストーラを生成（または Releases からダウンロード）:
   ```bash
   ./bundle/build-dmg.sh
   open dist/HoneyView-0.1.0-arm64.dmg
   ```
2. マウントされたウィンドウで **`HoneyView.app`** を **`Applications`** フォルダへドラッグします。
3. アプリケーションフォルダまたは Spotlight から **HoneyView** を起動します。

> **注意（Ad-hoc 署名ビルド）:** 初回起動時に macOS Gatekeeper の警告が表示される場合は、`HoneyView.app` を右クリック → **開く** を選択するか、ターミナルで `xattr -cr /Applications/HoneyView.app` を実行してください。

### 方法 2: ソースからビルドして実行

**動作要件:** macOS 13.0 以降（Apple Silicon 推奨）、Rust `1.95+`（`rustup`）、Xcode Command Line Tools（`xcode-select --install`）。

```bash
# フォルダ・画像・アーカイブを指定して直接起動
cargo run --release -- ~/Downloads

# ワークスペースの全ユニットテストを実行
cargo test --workspace

# 署名済み .app バンドルのみビルド
./bundle/build-app.sh
open dist/HoneyView.app
```

## キーボードショートカット

### 画像ビューア

| 操作 | ショートカット |
|---|---|
| 次／前のページ | `Space`, `PgDn`, `→`, `↓` / `Backspace`, `PgUp`, `←`, `↑`, マウスホイール |
| 1ページシフト（見開き補正） | `Shift + →` / `Shift + ←` |
| 10ページ移動／先頭・末尾 | `Cmd + PgDn` / `Cmd + PgUp` / `Home`, `End` |
| 前／次のフォルダ・アーカイブ | `[` / `]` |
| 見開き切替／左→右／右→左 | `2` / `7` / `6` |
| 原寸(100%)／ウィンドウ合わせ／幅合わせ | `0` / `1` または `9` / `8` |
| 拡大／縮小／倍率固定 | `+` / `-` / `Cmd + K` / トラックパッドピンチ / `Cmd + ホイール` |
| 回転(右・左)／反転(左右・上下) | `Cmd + R` / `Cmd + L` / `Cmd + M` / `Cmd + F` |
| リサンプリングシェーダ切替 | `S` (`Nearest` / `Bilinear` / `Bicubic` / `Lanczos3`) |
| 色反転／EXIF 自動回転切替 | `I` / `E` |
| 書庫内画像リスト／UI 非表示 | `Enter`（書庫内: 画像リスト、フォルダ: UI 非表示）、`H`（UI 非表示） |
| ファイルマネージャ切替 | `F` |
| ブックマーク登録／一覧パネル | `B` / `F3` |
| EXIF ＆ GPS オーバーレイ | `Tab` |
| フルスクリーン | `Cmd + Enter`, `Ctrl + Cmd + F`, `F11`, 中クリック |
| ファイルを開く／Finder 表示／ゴミ箱 | `Cmd + O` / `Shift + Cmd + R` / `Delete`, `Cmd + Backspace` |
| 終了 | `ESC`, `Cmd + W`, `Cmd + Q` |

### ファイルマネージャ（`F`）

| 操作 | ショートカット |
|---|---|
| 選択移動 | `↑`, `↓`, `←`, `→` |
| フォルダ／書庫／画像を開く | `Enter`, `Space`, ダブルクリック |
| 親フォルダへ移動 | `Backspace` |
| 選択項目をゴミ箱へ移動 | `Delete`, `Cmd + Backspace`, 右クリックメニュー |
| 選択項目の名前変更 | `F2`, 右クリックメニュー |
| Finder で表示 | `Shift + Cmd + R`, 右クリックメニュー |
| ブックマーク＆履歴パネル | `F3` |
| ビューアへ戻る | `F`, `ESC` |

## アーキテクチャ（Cargo Workspace）

```text
Honeyview-mac/
├── Cargo.toml                  # Workspace 定義
├── crates/
│   ├── hv-core/                # 共通型、D4 回転/反転行列、ViewState、AppConfig、BookmarkStore
│   ├── hv-vfs/                 # ImageContainer、ローカルフォルダ(mmap)、アーカイブ(ZIP/RAR/7Z/TAR)、ブラウザ＆自然順ソート
│   ├── hv-decoder/             # zune-jpeg SIMD 高速パス、image フォールバック、EXIF/GPS パーサ、サムネイル生成
│   ├── hv-cache/               # マルチスレッド優先度先読みスケジューラ＆メモリ上限付き LRU キャッシュ
│   ├── hv-renderer/            # wgpu Metal レンダラ、WGSL リサンプリングシェーダ(Bicubic/Lanczos3)、見開き描画
│   ├── hv-platform-macos/      # objc2 macOS 連携（NSOpenPanel、NSWorkspace Finder/Maps、NSFileManager ゴミ箱）
│   └── hv-app/                 # メインバイナリ、winit イベントループ、ファイルマネージャ、オーバーレイ＆ダーク UI
└── bundle/
    ├── Info.plist              # macOS バンドル情報＆ファイル関連付け
    ├── AppIcon.icns            # マルチ解像度アプリアイコン
    ├── build-app.sh            # dist/HoneyView.app ビルド＆Ad-hoc 署名
    └── build-dmg.sh            # dist/HoneyView-*.dmg インストーラ生成
```

## ライセンス

MIT License
