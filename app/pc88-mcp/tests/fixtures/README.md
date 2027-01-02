# stdio の固定参照

`bubilator88core_stdio.json` は、Bubilator88Core `60c3cbd82d71aaa3c171e04f57d343a1933ff2f5` の `bubilator88-mcp` を Windows x64 で stdio 起動して採取した。ROM は `N88.ROM` に `F3 00 76`（DI、NOP、HALT）を置いた。D88 は 256 バイトのゼロ埋めセクターを一つずつ持つ `MCP FIRST`／`MCP SECOND` の2イメージで、初期状態では挿入していない。初期設定は N88 V2、4 MHz。各呼び出しの直後に `status` を読み、`trace` に記録した。

JSON-RPC ID は全応答を照合してから省略した。ローカルの絶対パスは `{fixture}` に置換した。PNG は MIME 型と IHDR の寸法、空の文字画面は行数を記録した。`catalog` は対象14ツールの参照スキーマ、`other_tools` は範囲外の参照ツール名を保持する。

| ケース | 参照で観測した動作 | PC88Air 契約 |
| --- | --- | --- |
| `pause`／`resume` | ヘッドレスの一覧に含み、直接呼ぶとツールエラー | 画面付きで列挙し、ヘッドレスでの直接呼び出しもツールエラー |
| `set_volume` | 参照にないツール | PC88Air独自。画面付きだけで列挙し、ヘッドレスでの直接呼び出しはツールエラー。`status` の `pc88air.volume` に反映する |
| `set_write_protect` の `protected` を省略 | スキーマでは必須。実行時は `true` を適用 | スキーマに合わせて必須。エラー時は従前状態を維持 |
| `status` | 参照の既存フィールドと媒体状態 | 既存フィールドを保ち、イメージ番号と `pc88air` 状態（音量を含む）を追加 |
| ファイル引数 | スキーマでは絶対パスを案内 | 相対パスと `~` を拒否 |
| `mount_disk` の `image` | スキーマは下限0。存在しないイメージは拒否 | 入力範囲は0〜255。存在しないイメージも拒否 |
| `reset` の `ext_ram` | 固定 Core にはなく、のちの `bf0e892` にある（`none`、`128kb`、`1mb`。コールドだけ） | スキーマに加える。固定カタログの照合ではこの項目を除く。状態の `ext_ram` と `pc88air.active_boot.ext_ram` に反映する |
| reset | 固定 Core でコールド時にクロックを変更 | コールドとウォームを区別し、明示指定と適用待ち設定の優先順を適用 |
| `read_memory`、`wait_for`、`capture_audio`、`watch_add`／`watch_list`／`watch_remove`、`save_state`／`load_state` | 固定参照の `other_tools` にあり、スキーマは採取していない | Bubilator88Core `60c3cbd` のソースに合わせる。カタログの照合では名前が `other_tools` にあることだけ確かめる |
| アドレス引数 | `load_symbols` の名前も受け付ける | `load_symbols` がないので数値と16進表記だけ |
| `read_memory` | `cpu` 空間はバンク切り替えを通して読む | 同じ。メイン CPU の読み出しは GVRAM の ALU 比較を含めてラッチを変えない |
| `watch_add` のID | 短い UUID | 1から振る整数。停止時の文に命令の PC、書き込み先、変更前後の値、フレーム、T を含める |
| ウォッチで止まる操作 | `run_frames`、`step`。ブレークポイントもある | `key`、`type_text`、`wait_for`、`capture_audio`、`run_sequence` も止まる。ブレークポイントはない。サブ CPU の `step` ではウォッチを見ない。書き込んだ命令は、フレームの境目をまたいでも最後まで実行してから止める |
| `wait_for` | `text` か `stable_frames` | PC88Air独自に `changed`、`hash`、`region`（640×400 内の矩形）を加え、画面の条件では矩形の FNV-1a 64 ビットハッシュを返す |
| `capture_audio` | 44.1kHz の WAV、音源別と毎秒の RMS | 48kHz（コアの出力そのまま）。音源別の RMS はなく、開始・終了フレーム、サンプル数、左右のピークを返す。独自の `audio` で WAV を音声コンテンツとしても返す |
| `save_state`／`load_state` | `.b88s`、`path` が必須 | `.p88s`（Bubilator88 と非互換）。独自の `name` でセッション内に16個まで保持し、`path` は必須でない。`load_state` はヘッドレスだけで、保存後に D88 が変わっていれば拒否する。ウォッチは残す |
| `run_sequence` | 参照にない（`record_start`／`replay` は別物） | PC88Air独自。全ステップを検査してから実行し、撮影点ごとの PNG とフレーム、任意で全区間の WAV を返す |
| `measure_speed` | 参照にない | PC88Air独自。1フレームずつ実行し、ホストでの所要時間（平均、中央値、p99、最大）、ゲストのフレーム長、速度、間に合わなかったフレーム数を返す。画面と音のハッシュ、T-stateは決定的で、別のホストやビルドが同じ仕事をしたことの確認に使う。時間はホストごとに変わる。ウォッチは実行を遅くするので、あれば拒否する |

`handler_replays_the_pinned_reference` はこの要求列を PC88Air の JSON-RPC ハンドラーに入力し、応答 ID、エラー分類、成功時の内容、呼び出し直後の状態を照合する。ステップ結果は実行数、PC、次命令を照合する。レジスター初期値・表示形式にはコア間の差がある。試験 ROM の HALT 後に参照が命令の位置 `0002`、PC88Air が次の位置 `0003` を報告する差を記録した。フレーム周期の差を含むため、この要求列ではフレームレート差を 0.1 Hz 未満、T-state 差を参照値の 0.1% にステップ境界の 5 T-state を加えた範囲で照合する。
