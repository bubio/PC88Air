# PC88Air

[English](README.md) | 日本語

<p align="center">
  <img src="assets/rounded.png" alt="PC88Air" width="128" height="128">
</p>

Rustで書かれた、小さくて軽いNEC PC-8801シリーズのエミュレーターです。ゲームも入った**全部入り**です。

<p align="center">
  <a href="https://github.com/bubio/PC88Air/releases/latest">
    <img src="https://img.shields.io/github/v/release/bubio/PC88Air" alt="Latest Release">
  </a>
  <a href="https://github.com/bubio/PC88Air/blob/main/LICENSE">
    <img src="https://img.shields.io/github/license/bubio/PC88Air" alt="License">
  </a>
  <a href="https://www.rust-lang.org/">
    <img src="https://img.shields.io/badge/Rust-1.100-orange?logo=rust" alt="Rust 1.100">
  </a>
  <a href="https://github.com/bubio/PC88Air/actions/workflows/windows.yml">
    <img src="https://github.com/bubio/PC88Air/actions/workflows/windows.yml/badge.svg" alt="Windows">
  </a>
  <a href="https://github.com/bubio/PC88Air/actions/workflows/macos.yml">
    <img src="https://github.com/bubio/PC88Air/actions/workflows/macos.yml/badge.svg" alt="macOS">
  </a>
  <a href="https://github.com/bubio/PC88Air/actions/workflows/linux.yml">
    <img src="https://github.com/bubio/PC88Air/actions/workflows/linux.yml/badge.svg" alt="Linux">
  </a>
  <a href="https://github.com/bubio/PC88Air/releases/latest">
    <img src="https://img.shields.io/github/downloads/bubio/PC88Air/total.svg" alt="Downloads">
  </a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="PC88Airで動くFLAPPY 88" width="752">
</p>

## 全部入り

ZIPを展開して、ゲームをウィンドウにドロップすれば、すぐに遊べます。同梱の3本にはBIOS ROMもいりません。

- **オリジナルのPC-8801用ゲーム3本**（`games/` フォルダー）
  - **88 WARS**: タワーディフェンス。攻め込むライバル機からパソコンショップを守ります
  - **LUMINAS**: 短編RPG。火の消えた灯台に、もう一度明かりをともします
  - **FLAPPY 88**: 1画面アクション。使うキーは1つだけです
- **フォント**（漢字も入っています）
- **YM2608のリズム音源**
- **SDL3**（実行ファイルに組み込み済み。ほかに入れるものはありません）

### ほかのゲームにはBIOSが必要

PC-8801のBIOS ROMだけは同梱できません。同梱のゲームは内蔵の小さな起動ROMで動きますが、BASICやほかの多くのソフトにはBIOS ROMが必要です。次のどちらかで用意してください。

- **互換ROMをダウンロードする**。[PBIOS](http://retropc.net/cisc/m88/download.html) か [PC88Behavior](https://github.com/uraraworks/PC88Behavior) を作者のページから入手します。
- **自分で用意する**。お持ちのPC-8801から吸い出したROMを使います。

## PC88Airの特徴

- **Rust製**。CPU、映像、音源、ディスクまで、すべてRustで書いています。SDL3は、画面、音声、キーボードとの橋渡しだけに使います。
- **処理が軽い**。約20年前のノートPC（2007年のMacBook Pro、Core 2 Duo）でも、Raspberry Pi Zero 2 Wでも動きます。
- **フットプリントが小さい**。ダウンロードはゲーム込みで5MB未満、本体は実行ファイル1つ、メモリの使用は50MB未満です。

## はじめかた

1. お使いの環境に合ったZIPを展開し、PC88Airを起動します。

   | 環境 | ファイル | 起動するもの |
   | --- | --- | --- |
   | Windows 64bit | `pc88air-<version>-windows-x64.zip` | `pc88air.exe` |
   | Windows 32bit | `pc88air-<version>-windows-x86.zip` | `pc88air.exe` |
   | macOS Apple silicon（macOS 12以降） | `pc88air-<version>-macos-apple-silicon.zip` | `PC88Air.app` |
   | macOS Intel（macOS 12以降） | `pc88air-<version>-macos-intel.zip` | `PC88Air.app` |
   | Linux 64bit（Ubuntu 22.04以降） | `pc88air-<version>-linux-x64.zip` | `./pc88air` |
   | Linux ARM 64bit（Ubuntu 22.04以降、Raspberry Pi OS 64bit Bookworm以降） | `pc88air-<version>-linux-arm64.zip` | `./pc88air` |
   | Linux ARM 32bit（Raspberry Pi OS 32bit Bookworm以降） | `pc88air-<version>-linux-armhf.zip` | `./pc88air` |

   Raspberry Pi Zero 2 Wでも動きます。

2. BIOS ROMがなければ「ROMなしで始める」を選びます。あれば「ROMフォルダーを選択」で、`N88.ROM` の入ったフォルダーを選びます。この画面から、上の2つの配布ページも開けます。
3. `games/` のゲームをウィンドウにドロップします（例: `games/flappy88/flappy88.d88`）。読み込み中は数秒ほど画面が真っ黒になります。

次からはPC88Airを起動するだけで、前回の続きから遊べます。`Ctrl+F11` で、ディスク、CPUクロック、BASICモードを変えるメニューが開きます。

- macOSでは、Appleの公証を受けていないため、初回の起動がブロックされることがあります。「システム設定」の「プライバシーとセキュリティ」で許可するか、アプリを「アプリケーション」に移してから、ターミナルで次のコマンドを実行してください。

  ```sh
  xattr -dr com.apple.quarantine /Applications/PC88Air.app
  ```

- ゲームは、プレイ中にD88ファイルへ書き込みます。元のまま残したいディスクイメージは、コピーを使ってください。
- ゲームだけを、ほかのエミュレーター用に[PC88 GAMES](https://pc88-games.bubio.workers.dev)から入手することもできます。

## 文書

| 文書 | 内容 |
| --- | --- |
| [操作マニュアル](docs/manual.ja.md) | 導入、コマンドライン、キーボード、コントローラー、設定、MCPでの操作、困ったとき |
| [ビルド手順](docs/building.ja.md) | ソースからのビルド、テスト、配布物の作成 |

## ライセンス

PC88Air本体、[アプリアイコン](assets/AppIcon.png)、自作の8×8 ANKフォント、[リズム音源6点](crates/pc88-storage/assets/rhythm)は [MIT License](LICENSE) で配布します。

東雲フォント由来の漢字と8×16の代替グリフには[東雲フォントのライセンス](crates/pc88-machine/assets/Shinonome-LICENSE.txt)が適用されます。SDL3とRustの依存クレートのライセンスは、配布物の `licenses/` と `THIRD-PARTY-LICENSES.txt` にあります。

同梱のゲームは無料ですが、利用条件は別です。ディスクイメージは営利目的で使えません。再配布するときは、各ゲームのフォルダーにある文書も一緒に渡してください。

---

PC-8801は日本電気株式会社（NEC）の製品です。PC88AirはNECとは関係ありません。
