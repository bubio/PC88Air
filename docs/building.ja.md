# PC88Airのビルド

[English](building.md) | 日本語

PC88AirはRustで書かれています。ツールチェーンは `rust-toolchain.toml` でRust 1.100.1に固定しており、rustupを入れておけば最初の `cargo` 実行時に自動で入ります。依存クレートは `Cargo.lock` で固定しているので、`--locked` を付けてビルドしてください。

SDL3（3.4.22）は、`Cargo.lock` で固定した `sdl3-src` クレートのソースからCMakeで作り（初回のビルドだけ）、実行ファイルに静的リンクします。配布物は実行ファイルとライセンス文書だけで、SDL3を別途入れる必要はありません。

| OS | ターゲット | 状態 |
| --- | --- | --- |
| Windows 64bit（x64） | `x86_64-pc-windows-msvc` | Tier 1 |
| Windows 32bit（x86） | `i686-pc-windows-msvc` | 対応 |
| macOS Apple silicon | `aarch64-apple-darwin` | 対応（macOS 12以降） |
| macOS Intel | `x86_64-apple-darwin` | 対応（macOS 12以降） |
| Linux 64bit（x64） | `x86_64-unknown-linux-gnu` | 対応（Ubuntu 22.04以降） |
| Linux ARM 64bit（arm64） | `aarch64-unknown-linux-gnu` | 対応（Ubuntu 22.04以降、Raspberry Pi OS 64bit Bookworm以降） |
| Linux ARM 32bit（armhf） | `armv7-unknown-linux-gnueabihf` | 対応（Raspberry Pi OS 32bit Bookworm以降。Raspberry Pi 2／Zero 2以降） |

## ソースの取得

```sh
git clone https://github.com/bubio/PC88Air.git
cd PC88Air
```

開発文書（`docs/dev/`）は非公開のサブモジュールです。ビルドには不要です。

## 手順の全体

どのOSでも、`scripts/` にある同じ役割の3つのスクリプトを順に使います。ローカルでもCIでも同じスクリプトを実行します。

| 手順 | Windows | macOS | Linux | すること |
| --- | --- | --- | --- | --- |
| テスト | `test-windows.ps1` | `test-macos.sh` | `test-linux.sh` | 書式確認、全テスト、clippy |
| ビルド | `build-windows.ps1` | `build-macos.sh` | `build-linux.sh` | 配布物の中身（ゲームを除く）を `dist/pc88air-<version>-<os>-<arch>/` に作って確認する |
| 配布物 | `package-windows.ps1` | `package-macos.sh` | `package-linux.sh` | ビルドの出力を作り直さずに、ゲームを加えてZIPにし、確認する |

ビルドの出力は次のとおりです。そのまま起動して確かめられます。

| OS | 出力 |
| --- | --- |
| Windows | `dist\pc88air-<version>-windows-<arch>\pc88air.exe` |
| macOS | `dist/pc88air-<version>-macos-<arch>/PC88Air.app` |
| Linux | `dist/pc88air-<version>-linux-<arch>/pc88air` |

Windowsの `<arch>` は `x64` と `x86` です。macOSの `<arch>` は、Apple siliconでは `apple-silicon`、Intel Macでは `intel` です。ユニバーサルバイナリーは作らず、ビルドしたMacのアーキテクチャーの物だけを作ります。Linuxの `<arch>` は `x64`、`arm64`、`armhf` です。

スクリプトは引数を取りません。例外は、取得済みのクレートで済ませるWindowsの `-Offline`、32ビット版を作るWindowsの `-Arch x86`、32ビットARM版をクロスビルドするLinuxの `armhf` です。`cargo run` などの開発中の操作は、どのOSでもCargoを直接使えます。

```sh
cargo run -p pc88air -- -romdir "$HOME/PC88/roms" "$HOME/PC88/disks/game.d88"
```

SDLのビルドは、プロファイル（DebugとRelease）ごとに初回だけ数分かかります。2回目からはCargoが再利用します。

## 必要なもの（全OS共通）

- [rustup](https://rustup.rs/)
- CMake（SDLのビルドに使う）
- [cargo-about](https://github.com/EmbarkStudios/cargo-about) 0.9.3（ビルドに使う）

```sh
cargo install cargo-about --version 0.9.3 --locked --features cli
```

ビルドの出力には、組み込んでいるRustクレートのライセンスを `THIRD-PARTY-LICENSES.txt` に、SDLのライセンスを `licenses/SDL3-LICENSE.txt` に入れます。cargo-aboutの設定は `about.toml`（受け入れるライセンスの一覧）と `about.hbs`（出力の書式）です。一覧にないライセンスのクレートが依存関係に入ると、ビルドが失敗します。cargo-aboutの版を変える場合は、ビルドスクリプト（`scripts/common-windows.ps1`、`scripts/build-macos.sh`、`scripts/build-linux.sh`）の版と、CI（`.github/workflows/windows.yml`、`macos.yml`、`linux.yml`）の版とSHA-256をそろえて変えます。テストにはcargo-aboutは不要です。

## 同梱するゲーム

`package-*` は、`scripts/games.txt` にある自作ゲームのZIPを[PC88 GAMES](https://pc88-games.bubio.workers.dev)から取得し、文書ごと `games/<name>/` に入れます。ZIPはSHA-256で検証し、`target/games` に残して使い回すので、ネットワークが要るのは初回だけです。

サイトのゲームを更新したら、`scripts/games.txt` のSHA-256を書き換えます。ゲームやD88の名前を変えたときは、`docs/manual.md`、`docs/manual.ja.md` と、`.github/workflows/windows.yml` の `clean-distribution` の一覧もそろえます。

## アイコンの更新

元画像 `assets/AppIcon.png`（1024×1024）を差し替えたときは、WindowsのPowerShell 7で `./scripts/build-icons.ps1` を実行します。角丸の `assets/rounded.png`（macOSの.appとREADME）、`assets/window.png`（SDLウィンドウ）、`assets/pc88air.ico`（Windows実行ファイル）をまとめて更新します。生成済みのファイルをリポジトリに含めているので、通常のビルドではこの手順は不要です。

## Windows（64bit／32bit）

### 必要なもの

- Visual Studio 2022以降のBuild Tools（「C++ によるデスクトップ開発」。MSVCとWindows SDKを含む）
- PowerShell 7以降（`pwsh`）
- CMake（`winget install Kitware.CMake`。`cmake` がPATHにあること）
- Git

### テスト、ビルド、配布物

```powershell
./scripts/test-windows.ps1
./scripts/build-windows.ps1
./scripts/package-windows.ps1
```

`build-windows.ps1` は、プロファイルに基づく最適化（PGO）でビルドし、SDLとCランタイムを静的リンクします。ROMを使わない学習用の負荷（`crates/pc88-app/examples/pgo_train.rs`）を計測付きでビルドして実行し、得たプロファイル（`target\pgo\<target>\pc88air.profdata`）を使って本番をビルドします。プロファイルの結合に使う `llvm-profdata` は、`rust-toolchain.toml` の `llvm-tools` コンポーネントとしてrustupが入れます。エミュレーションの結果は変わりません。実行ファイルがDLL（VCRUNTIME、SDL3）に依存しないことと、埋め込んだバージョン情報、`--sdl-smoke-test` を確認します。

`package-windows.ps1` は `dist\pc88air-<version>-windows-<arch>.zip` を作ります。ZIPの中では、Linuxと同じく `pc88air-<version>-windows-<arch>` フォルダーにファイルをまとめます。出力フォルダーに決まったファイル以外があると失敗します。

PowerShellは裸の `--` を取り除くので、`cargo run` に引数を渡すときは `'--'` と引用します。

### 32ビット版（x86）

64ビットのWindowsでクロスビルドし、テストとPGOの学習もそのまま実行します。必要なものはx64と同じで、Rustのターゲットだけを加えます。

```powershell
rustup target add i686-pc-windows-msvc
./scripts/test-windows.ps1 -Arch x86
./scripts/build-windows.ps1 -Arch x86
./scripts/package-windows.ps1 -Arch x86
```

## macOS（Apple silicon／Intel）

### 必要なもの

- Xcode Command Line Tools（`xcode-select --install`）
- CMake（`brew install cmake` または `sudo port install cmake`）

### テスト、ビルド、配布物

```sh
scripts/test-macos.sh
scripts/build-macos.sh
scripts/package-macos.sh
open dist/pc88air-*-macos-*/PC88Air.app
```

`build-macos.sh` は `PC88Air.app` を組み立て、WindowsやLinuxと同じく、マニュアルとライセンスを横に並べます。

- `Contents/MacOS/pc88air` がCLIとMCPを兼ねる実行ファイルです。SDLを静的リンクしているので、システムのライブラリとフレームワークにだけ依存します。
- `Contents/Resources` に、`assets/rounded.png` から生成した `AppIcon.icns` を収めます。

依存ライブラリ、`--sdl-smoke-test`、ヘッドレスMCPの起動を確認し、アプリをアドホック署名して検証します。Developer ID署名と公証は行いません。macOSの `sips`、`iconutil`、`plutil`、`codesign` を使います。

対応する最低のmacOSは、`.cargo/config.toml` の `MACOSX_DEPLOYMENT_TARGET`（12.0）で、RustとSDLの両方に効きます。`build-macos.sh` はこの値を `Info.plist` の `LSMinimumSystemVersion` に書き、実行ファイルの最低版と一致するかを確かめます。この値を変えたときは、SDLを作り直すため `cargo clean -p sdl3-sys` を実行してください（`sdl3-sys` はこの値の変化を検知しません）。

`package-macos.sh` は `dist/pc88air-<version>-macos-<arch>.zip` を作ります。ZIPの中では、ほかのOSと同じく `pc88air-<version>-macos-<arch>` フォルダーにファイルをまとめます。展開した先（空白を含むパス）で署名と起動を確認します。

## Linux（x64／arm64／armhf）

### 必要なもの

- Cコンパイラーとリンカー、binutils（`build-essential` など）
- CMake、`pkg-config`、`zip`、`unzip`、`curl`
- SDLのドライバーの開発用パッケージ

```sh
sudo apt install build-essential cmake pkg-config zip unzip curl \
    libasound2-dev libpulse-dev libpipewire-0.3-dev \
    libx11-dev libxext-dev libxrandr-dev libxcursor-dev libxfixes-dev libxi-dev \
    libxss-dev libxtst-dev libxkbcommon-dev \
    libwayland-dev wayland-protocols libdecor-0-dev \
    libdrm-dev libgbm-dev libegl1-mesa-dev libgl1-mesa-dev libgles2-mesa-dev \
    libdbus-1-dev libibus-1.0-dev libudev-dev
```

SDLは、入っている開発用パッケージに応じてX11／Wayland／ALSA／PulseAudio／PipeWireのドライバーを組み込みます。これらのライブラリは実行時に読み込むので、一部がない環境でも起動します。パッケージを足した後は `cargo clean -p sdl3-sys` でSDLを作り直してください。

### テスト、ビルド、配布物

```sh
scripts/test-linux.sh
scripts/build-linux.sh
scripts/package-linux.sh
./dist/pc88air-*-linux-x64/pc88air -romdir "$HOME/PC88/roms" "$HOME/PC88/disks/game.d88"
```

`test-linux.sh` はSDLのダミードライバーでテストするので、画面のない環境でも動きます。

`build-linux.sh` は、Windowsと同じ学習用の負荷でPGOを使ってビルドします（プロファイルは `target/pgo/<target>/pc88air.profdata`）。SDLを共有ライブラリとして必要としないこと、`--sdl-smoke-test`、ヘッドレスMCPの起動を確認し、問題があれば出力を残さずに失敗します。

Ubuntu 22.04以降で動くように、実行ファイルがglibc 2.35（Ubuntu 22.04）以下を要求することも確認します。新しいディストリビューションでビルドすると、より新しいglibcを要求して失敗することがあります。配布する物はUbuntu 22.04（またはそれより古いglibcの環境）でビルドしてください。新しい環境向けのローカルなビルドでよければ、`PC88AIR_ALLOW_NEWER_GLIBC=1` で警告に下げられます。

`package-linux.sh` は `dist/pc88air-<version>-linux-<arch>.zip` を作り、展開した先で起動を確認します。

### 32ビットARM（armhf）

64ビットのLinuxでクロスビルドし、テストとPGOの学習はQEMUで実行します。arm64のUbuntuでは、上の開発用パッケージの代わりに `:armhf` を付けたものを入れます（x64のUbuntuでは、armhfのパッケージを配る `ports.ubuntu.com` をaptに加える必要があります）。

```sh
sudo dpkg --add-architecture armhf
sudo apt update
sudo apt install g++-arm-linux-gnueabihf libc6-dev:armhf libstdc++6:armhf qemu-user-static
rustup target add armv7-unknown-linux-gnueabihf
sudo scripts/register-qemu-arm.sh   # 再起動するまで有効
scripts/test-linux.sh armhf
scripts/build-linux.sh armhf
scripts/package-linux.sh armhf
```

ARMv7とNEONを使うので、ARMv6の初代Raspberry PiとZeroでは動きません。

## ミューテーションテスト

[cargo-mutants](https://mutants.rs/)でコードを1か所ずつ壊し、テストが失敗するかを調べます。どのテストも失敗しなければ、その動作は確かめられていない可能性があります。手元で使う補助で、`test-*` とCIには含めません。

```sh
cargo install cargo-mutants --version 27.1.0 --locked
scripts/test-mutants.sh          # devから変えた行（未コミットの変更を含む）
scripts/test-mutants.sh main     # mainから変えた行
scripts/test-mutants.sh dev -j3  # 2番目以降はcargo-mutantsの引数
```

変更したクレートと、`pc88-machine`、`pc88-app`、`pc88-mcp` のテストを使います。結果は `target/mutants.out/` に残り、見逃しの一覧は `missed.txt` です。終了コードの2は見逃し、3はタイムアウトがあることを示します。見逃しには、壊しても動作が変わらないものも混ざるので、1つずつ確かめてください。

壊したコードがメモリを取り続けることがあるので、1GBを超えたテストのプロセスは止め、見つかった変異として数えます（Linuxではアドレス空間4GB）。テストが起動した別のプロセスには効きません。該当するのは `apps/pc88air` のテストだけです。

設定は `.cargo/mutants.toml` です。クレート全体は `cargo mutants -p pc88-irq --test-package pc88-irq,pc88-machine` のように直接調べます。差分に `apps/pc88air` の変更があると、並列数（`-j`）の分だけ一時フォルダーでSDLを作り直すので、数分長くかかります。

## CI

GitHub Actionsで、ローカルと同じスクリプトを実行します。どのジョブも、テスト、ビルド、配布物の順に実行し、ZIPを成果物として保存します。

- `.github/workflows/windows.yml`: Windowsのx64版とx86版を別々に作ります。どちらもx64のランナーでビルドしてテストします。手動実行とリリースのときは、新しいランナーにZIPを展開し、ヘッドレスMCPと、画面付きの起動と終了も確認します。
- `.github/workflows/macos.yml`: macOSのApple silicon版とIntel版を別々に作ります。Apple silicon版は `macos-26`、Intel版は `macos-26-intel` のランナーで、それぞれネイティブにビルドしてテストします。Apple silicon版は、`main` へのpushと `main` 向けのpull request、リリース、手動実行のときだけ動き、`dev` などへのpushではIntel版だけが動きます。2つは独立したジョブなので、一方が失敗したり取り消されたりしても、もう一方の配布物はReleaseに添付されます。
- `.github/workflows/linux.yml`: Linuxのx64版、arm64版、armhf版を別々に作ります（Ubuntu 22.04）。armhf版はarm64のランナーでクロスビルドし、QEMUでテストします。

どのジョブも [Swatinem/rust-cache](https://github.com/Swatinem/rust-cache) で、GitHub Actionsのキャッシュに依存クレートとビルド済みの依存（`sdl3-sys` が作ったSDLを含む）を保存します。キャッシュのキーには `Cargo.lock`、ツールチェーン、`.cargo/config.toml` が入るので、SDLの版やmacOSの最低版を変えると作り直されます。

pushとpull requestでは、ビルドに関わるファイルが変わったときだけ動きます。配布物に同梱する文書（`docs/manual.md`、`docs/manual.ja.md`、`LICENSE`）だけの変更では動きません。

## リリース

1. `Cargo.toml` の `[workspace.package]` の `version` と、`[workspace.metadata]` の `build-number`（macOSの `CFBundleVersion` と、Windowsのファイルバージョンの4番目の数字。リリースごとに1ずつ増やす）を上げてコミットし、pushする。
2. GitHubで `v<version>`（例: `v1.0.0`）のタグのReleaseを作り、公開する。

公開すると、Windows（x64とx86）、macOS（Apple siliconとIntel）、Linux（x64、arm64、armhf）のCIがそれぞれビルドと配布物の確認を行い、`.github/workflows/publish-release-assets.yml` が配布物をReleaseに添付します。Windowsはクリーンな環境での確認（`clean-distribution`）も行います。タグと `version` が一致しない場合は、添付せずに失敗します。

## テストに使う資産

ROMとゲームのディスクイメージはリポジトリに含めません。自動テストは合成した資産で動きます。実ROMやD88を使う確認の手順と記録は、開発文書（`docs/dev/`）にあります。
