# KkulPix（クルピクス / 꿀픽스）

> **Apple Silicon macOS向けに Rust + Metal (`wgpu`) で構築された超高速・広告なしのネイティブ画像・RAW・アニメーション・書庫ビューア**

[English](README.md) | [한국어](README.ko.md) | [日本語](README.ja.md)

---

## 主な特徴

- **Apple Silicon ネイティブ & 完全広告なし**
  - Rust + `winit` + `wgpu` (Metal GPU) + `egui` + `objc2` による軽量ネイティブ設計。瞬時の起動、アイドル時 CPU 0.5% 未満、HiDPI/Retina 高精細表示を実現し、広告やトラッキングは一切ありません。
- **幅広い画像フォーマットに対応（静止画・RAW・HDR・ベクター・アニメーション）**
  - **標準フォーマット**: JPEG (`zune-jpeg` ARM64 NEON SIMD)、PNG、APNG、WebP、GIF、BMP、TIFF、TGA、ICO、PNM、QOI、DDS
  - **次世代・Apple ネイティブ**: HEIC / HEIF / HIF、AVIF、Animated AVIF (`avis`)、JPEG XL (`jxl`, macOS 14+ ImageIO + 純Rust `jxl-oxide` フォールバック)
  - **HDR & ベクター**: OpenEXR (`exr`) / Radiance HDR (`hdr`)（リアルタイム ACES トーンマッピング対応）、SVG / SVGZ (`resvg`)
  - **イラスト・デザイン**: Photoshop (`psd`)、Clip Studio Paint (`clip` インメモリ SQLite プレビュー抽出)
  - **カメラ RAW**: DNG、CR2、CR3、CRW、NEF、NRW、ARW、SRF、SR2、ORF、RW2、RAF、PEF、IIQ、3FR、RWL（macOS `ImageIO` 経由）
  - **アニメーション再生**: Animated AVIF、GIF、WebP、APNG、HEICS の再生/一時停止 (`P`) およびコマ送り (`,` / `.`)
- **書庫ファイルの直接閲覧（一時展開なし）**
  - **ZIP / CBZ**、**RAR / CBR**、**7Z / CB7**、**TAR / CBT** をディスクへ展開せずメモリ上で高速閲覧。
  - 書庫内で **`Enter`** を押すと検索可能な **画像一覧モーダル** が開き、任意のページへ即座にジャンプできます。
- **スマート見開き（2ページ表示）& ウェブトゥーン連続スクロール**
  - **見開き表示**: 左→右 (`7`) と 右→左/コミック (`6`) に対応。見開き横長画像の自動単頁表示、表紙の単独表示、`Shift + ← / →` による1ページずれ補正、表示モードの自動保存に対応。
  - **ウェブトゥーンモード (`3`)**: 縦長コミックをシームレスに連続スクロール。
- **モニター別カラープロファイル (ICC / ICM) 管理 (`C`)**
  - ウィンドウが表示されている macOS モニターの ICC プロファイル (`NSScreen::colorSpace()`) を自動検出し、別モニターへ移動した際も自動で再キャリブレーションします。
  - 埋め込み ICC プロファイルを `moxcms` および macOS CoreGraphics ColorSync で正確に変換し、`C` キーで ON/OFF を即座に切り替え可能。
- **AI 生成プロンプトビューア (`Tab`)**
  - **Stable Diffusion (A1111 / Forge)**、**ComfyUI**、**NovelAI** の生成プロンプト・ネガティブプロンプト・各種パラメータを自動解析して表示し、ワンクリックでコピーできます。
- **EXIF メタデータ & Apple マップ GPS 連携**
  - **`Tab`** キーでカメラ・レンズ・露出・ISO・ICC プロファイル・GPS 座標（クリックで Apple マップ起動）を確認できます。
- **Metal GPU リアルタイム補間 & 変形**
  - WGSL シェーダーによる **Nearest** / **Bilinear** / **Bicubic** / **Lanczos3** (`S`) リサンプリング、90°回転、左右/上下反転、色反転、EXIF 自動回転。
- **内蔵ファイルマネージャー (`F`)・ブックマーク・状態自動保存**
  - サムネイル一覧、自然順ソート、リネーム (`F2`)、ゴミ箱移動 (`Delete` / `Cmd+Backspace`)、Finder 表示 (`Shift+Cmd+R`)。
  - 終了時の最終位置自動保存、手動ブックマーク (`B` / `F3`)、ウィンドウサイズ・見開き設定の自動復元。

---

## インストール方法

### 動作環境
- **macOS 13.0 (Ventura) 以降**（JXL / AVIF ハードウェアデコードは macOS 14+ 推奨）
- **Apple Silicon** (`arm64`: M1 / M2 / M3 / M4)

### 方法 1: `.dmg` インストーラーから導入
1. GitHub Releases から [Apple Silicon 版 KkulPix v0.1.4 の DMG](https://github.com/SANTAMAGO/KkulPix/releases/download/v0.1.4/KkulPix-0.1.4-arm64.dmg) をダウンロードします。
2. **`KkulPix.app`** を **`Applications`** フォルダへドラッグします。
3. `./bundle/build-dmg.sh` のローカルビルドは個人利用向けの Ad-hoc 署名を使用します。一般配布する場合は Apple の **Developer ID Application** 証明書による署名と Apple 公証（`xcrun notarytool`）を実施してください。

### 方法 2: ソースからビルド
```bash
git clone https://github.com/SANTAMAGO/KkulPix.git
cd KkulPix

# 直接起動
cargo run --release -- /path/to/image-or-archive

# オフラインでのパッケージ作成に必要な依存関係を取得
cargo fetch --locked

# KkulPix.app と DMG を生成
./bundle/build-dmg.sh
```
ビルドが完了すると、お使いの Mac に `dist/KkulPix.app` と `dist/KkulPix-0.1.4-arm64.dmg` が生成されます。`dist/` はビルド時に作成され、Git の追跡対象外です。

---

## キーボードショートカット

### ナビゲーション & レイアウト
| ショートカット | 動作 |
| :--- | :--- |
| `Space` / `→` / `↓` / `PgDn` / `ホイール下` | 次の画像 / ページ（ウェブトゥーン時は下スクロール） |
| `Backspace` / `←` / `↑` / `PgUp` / `ホイール上` | 前の画像 / ページ（ウェブトゥーン時は上スクロール） |
| `Cmd + PgDn` / `Cmd + PgUp` | 10ページ進む / 戻る |
| `Home` / `End` | 最初 / 最後の画像 |
| `[` / `]` | 前 / 次の兄弟フォルダまたは書庫 |
| `2` | 単頁 ↔ 見開き（2ページ）切り替え |
| `7` / `6` | 見開き 左→右 / 右→左（漫画） |
| `3` | ウェブトゥーン縦連続スクロールモード |
| `Shift + →` / `Shift + ←` | 見開きペアを ±1 ページずらす |

### ズーム・変形・カラー管理・アニメーション
| ショートカット | 動作 |
| :--- | :--- |
| `1` / `9` | ウィンドウに合わせる |
| `8` | 幅に合わせる |
| `0` / ダブルクリック | 100% 原寸 ↔ ウィンドウ合わせ切り替え |
| `+` / `-` / `Cmd + ホイール` / ピンチ | 拡大 / 縮小 |
| `Cmd + K` | ズーム倍率をロック |
| `Cmd + R` / `Cmd + L` | 右 / 左に 90° 回転 |
| `Cmd + M` / `Cmd + F` | 左右反転 / 上下反転 |
| `S` | GPU 補間フィルター切替 (`Nearest` → `Bilinear` → `Bicubic` → `Lanczos3`) |
| `C` | モニター別 ICC カラー管理 ON/OFF |
| `I` / `E` | 色反転 / EXIF 自動回転 ON/OFF |
| `P` / `,` / `.` | アニメーション再生·一時停止 / 前フレーム / 次フレーム |

### オーバーレイ・ブックマーク・ファイル管理
| ショートカット | 動作 |
| :--- | :--- |
| `Enter` | 書庫内の画像一覧を開く（フォルダ閲覧時は UI 非表示切替） |
| `Tab` | EXIF・ICC プロファイル・AI プロンプト表示切替 |
| `F` | 内蔵ファイルマネージャー表示切替 |
| `B` / `F3` | ブックマーク登録 / ブックマーク＆履歴パネル |
| `Cmd + O` | ファイル / 書庫を開く |
| `Shift + Cmd + R` | Finder で表示 |
| `Delete` / `Cmd + Backspace` | ゴミ箱へ移動 |
| `F2`（ファイルマネージャー） | ファイル名を変更 |
| `Cmd + Enter` / `F11` / 中クリック | フルスクリーン切替 |
| `Esc` / `Cmd + Q` | パネルを閉じる / 終了（位置・ウィンドウサイズ自動保存） |

---

## ライセンス

MIT License.
