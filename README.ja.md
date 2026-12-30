<!-- 対訳ファイル: README.md と README.ja.md は必ず同時に更新してください。 -->

[English](README.md) | [日本語](README.ja.md)

# CommandAgent

[![CI](https://github.com/Kewton/CommandAgent/actions/workflows/ci.yml/badge.svg)](https://github.com/Kewton/CommandAgent/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/license/mit)

**ローカルまたはプライベートな推論と自動パイプラインのための、検証可能で
サンドボックス化され、予算上限付きのコーディングエージェントランタイムです。**

CommandAgent は信頼できるローカルワークスペース内で動作し、モデル
プロバイダーとして Ollama、LM Studio、汎用の OpenAI 互換サーバー（OpenRouter の
routing を含む）、CommandInfer、Gemini、OpenAI、Anthropic を利用しながら、
最小ループまたは構造化されたプランでゴールをコードへ変えます。1 つの
プロンプトから始めることも、再利用できる YAML プランを生成することも、
UltraPlan で大きなゴールをフェーズに分割して途中の失敗を修復することも
できます。保証は実装されている範囲でのみ適用されます。

- **検証可能** — Run は実際に確かめた範囲を検証ステータス（Verification Status、
  `assurance`）として判定とは別に報告します。Run は `reduced` や `static` で
  終わることもあり、失敗することもあります。プロセスの終了コード `0` だけでは
  判定も検証ステータスも上がりません。証拠が欠けている場合や失敗した場合は
  失敗または未検証として報告され、検証済みの成功として扱われることはありません。
- **サンドボックス化** — OS サンドボックスのバックエンドが利用でき、実際に
  適用される場合に限ります: macOS は Seatbelt（`sandbox-exec`）、Linux は
  Landlock（kernel 5.13 以降）。バックエンドは実行開始時に判定され、Landlock の
  ABI1（kernel 5.13）未満、入れ子のサンドボックスで Seatbelt が使えない場合、
  Windows では `unavailable` と報告します。`commandagent --doctor` で確認
  できます。バックエンドごとの制約は [SECURITY.md](SECURITY.md) を参照して
  ください。
- **予算上限付き** — 運用者が費用上限（Spend Cap、`run budget`）を宣言した
  場合です。基準はプロバイダーが請求した金額（v1）または宣言した tariff（v2）
  です。既定では上限は適用されず、Run は運用者の宣言を選択するだけです。
  [run budget ガイド](docs/guide/ja/profile-tools.md)を参照してください。

## いつ使うか（When to use CommandAgent）

- **向いている用途: 自動パイプラインと CI／ヘッドレス実行。** 直接コマンドに
  `--summary-json` を付けると、機械可読な `verdict`、`assurance`、停止理由、
  evidence のパスと定義済みの終了コードが得られます。
  [ヘッドレス実行](docs/user/headless.md)を参照してください。
- **向いている用途: ローカルまたはプライベートな GPU 推論。** Ollama、
  LM Studio、CommandInfer（preset で `provider = "commandinfer"` と宣言）を
  手元のハードウェアで動かせます。
  [プロバイダガイド](docs/guide/ja/providers.md)を参照してください。
- **向いている用途: 監査と統制のあるワークフロー。** 実行前承認（Pre-flight
  Approval、Gate 1）、管理ポリシー（Admin Policy）の境界（管理ポリシー
  ディレクトリ、費用上限、固定カスタムツール）、証拠に裏付けられた検証
  ステータスにより、何が承認され何が実際に検証されたかを運用者側に記録
  できます。[SECURITY.md](SECURITY.md) と
  [用語の対応表](docs/README.md#terminology-crosswalk)を参照してください。
- **置き換えを目指さないもの: 自由形式の対話的なチャットコーディング。**
  開かれた会話型のコーディング支援が欲しい場合は、実行前承認と証拠を中心に
  作られたランタイムより、対話型のコーディング CLI のほうが適しています。
- **すべてのプラットフォームで使えるわけではありません。** Windows
  ネイティブのビルドはありません。対応する OS サンドボックスのバックエンドを
  適用できない環境では `unavailable` と報告します
  （[サポート対象プラットフォーム](#サポート対象プラットフォーム)を参照）。

## 60 秒でわかる流れ

1. **実行前に固定される承認。** ローカルで REPL を起動し、平文で依頼を入力し、
   Gate 1 カードを読んで、表示された正確なハッシュで確認します。

   ```bash
   commandagent --provider ollama --model "<your-model>"
   ```

   ```text
   commandagent> Create a CLI --pattern filter command
   commandagent> /confirm sha256:<card-hash>
   ```

   `/confirm`（または対話カードでの `y`）の前に Run は始まりません。カードは依頼、
   書き込み範囲、モデル、必須チェック、許可される範囲（その実行に限り
   `read,write,bash:verify`）を固定します。同じ流れは
   [CLI 入門](docs/user/getting-started-cli.md)で順に説明しています。
2. **OS サンドボックスと準備状態。** ファイルを変更する Run の前に
   `commandagent --doctor` でサンドボックスのバックエンドとプロバイダー
   到達性を確認します。macOS は Seatbelt、Linux は Landlock（kernel 5.13 以降）、
   バックエンドを適用できない環境では `unavailable` です。
   [SECURITY.md](SECURITY.md)を参照してください。
3. **運用者側の上限。** operator root の下に費用上限（`run budget`、v1 は
   プロバイダー請求額、v2 は宣言した tariff）を宣言します。Run はその宣言を
   選択するだけです。
   [run budget ガイド](docs/guide/ja/profile-tools.md)を参照してください。
4. **検証の判定と機械可読な出力。** ヘッドレス実行は終了コード `0` で終わっても、
   実際に確かめた範囲と受入が確認されたかを結果に報告します。

   ```bash
   commandagent --yes --no-footer --summary-json \
     --profile nextjs --ultra-plan-run "Create the app"
   ```

   最後の JSON 行と終了コードは[ヘッドレス実行](docs/user/headless.md)のとおりに
   読みます。`verdict` と `assurance` は別に報告され、プロセスの成功だけで受入が
   上がることはありません。最終的な受入が確認されていない Run は成功ではなく
   未検証（unverified）として報告されます。

## 主要な用語

CommandAgent は 4 つの標準的な概念で整理されています。**Run** は
`commandagent` の実行 1 回で、結果は実際に確かめた範囲を報告します。

| 概念 | 1 行の意味 |
| --- | --- |
| **承認（Approval）** | REPL と GUI では、実行前承認（Pre-flight Approval、Gate 1 確認カード）が依頼、書き込み範囲、モデル、必須チェックを固定し、確認するまで Run は始まりません。`--prompt` などの直接コマンドはこのカードなしで実行されます。 |
| **スタックテンプレート（Stack Template）** | スタックプリセット（Stack Preset、`profile`）がタスク種別（`generic`、`nextjs`、`python-cli`、`data`）のガイダンスと最低限のチェックを供給し、任意の固定ルールパック（Pinned Rule Pack、`pack`）が版とハッシュで固定された検証知識を追加します。 |
| **検証ステータス（Verification Status）** | Run が実際に獲得した、証拠に裏付けられた水準（`assurance`。例: `static`、`partial`、`full`）。最終判定とは別に報告されます。 |
| **管理ポリシー（Admin Policy）** | Run に対する任意の運用者所有の境界: 管理ポリシーディレクトリ（Admin Policy Directory、`operator root`）、費用上限（Spend Cap、`run budget`）、固定カスタムツール（Pinned Custom Tools、`profile tools`）。 |

CLI の実行前承認（Pre-flight Approval、Gate 1）確認カードは既定で英語で表示され、
`ja*` ロケール（`LANG=ja_JP.UTF-8`）、`--lang ja`、またはトップレベルの
`lang = "ja"` で日本語になります。`--lang en` とトップレベルの `lang = "en"` は
`ja*` ロケールを上書きします。管理 GUI は同じ Run を `/try/` から委譲し、ラベルは
現在も日本語（委譲された Run は `トライアル`）で表示されます。カードの構成は毎回
同じなので、
[訳の表](docs/guide/ja/tutorial.md#依頼を入力して-gate-1-カードを読む)
が日本語の各ラベルとその意味を対応付けます。

## デモ

以下の 2 本は、このリポジトリのビルドをローカルの Ollama モデルで動かして撮影した
実際の画面です。演出や編集はありません。REPL の出力、Gate 1 カード、phase の進捗、
最終判定はすべてバイナリが実際に出力したものです。変えているのは再生速度だけです。
ローカルモデルの実行は常に `full` で終わるとは限りません。

**CLI — REPL への依頼、Gate 1 カード、`y`、そして実行**

<p align="center">
  <img src="docs/assets/demo/cli-demo.gif" alt="CommandAgent REPL の実録: 依頼、`y` で確認した Gate 1 確認カード、phase 分割された実行" width="900">
</p>

2026-12-30 に `commandagent 0.1.28`（コミット `a5a7ccf5`）とローカルの Ollama モデル
`qwen3.6:27b-coding-nvfp4` で録画しました。既定のスコープで `--yes` を使わずに開始し、
Gate 1 カードを `y` で確認しています。最終判定は `full_success`、保証水準は `full` です。
試行回数: 1 回目（`cbf3ad8e`、full、113 秒）は成功行に誤った×が表示されたため使用せず
（#1651）、2 回目（`a5a7ccf5`、partial、122 秒）は生成 README に出力例が無くチェック C3
が実行されず、3 回目（`a5a7ccf5`、full、release gate pass、110 秒）を使用しました。
メタデータの再生速度: 起動時 2.0 秒、Gate 1 カード 6.0 秒、終了 1.0 秒のキャプチャ休止、
入力遅延 0.045 秒、待ち時間の上限 1.5 秒、最小フレーム 0.08 秒、10 fps、末尾 4.0 秒、
`Dispatching` から 6.0×（6.18 秒地点）、`2. Terminal projection` から 1 行 0.1 秒
（22.32〜30.42 秒）、`Status: completed`（24.32〜27.32 秒）・`Assurance: full`
（27.42〜30.42 秒）・`Release gate: pass`（30.42〜33.42 秒）で各 3.0 秒停止。
110 秒の実行を 43.5 秒の GIF にしています。

**GUI — 管理 GUI から Run を 1 本委譲する**

<p align="center">
  <img src="docs/assets/demo/gui-demo.gif" alt="CommandAgent 管理 GUI の実録: サンプル目標、Gate 1 カード、実行中の phase、full_success の結果" width="900">
</p>

2026-12-30 に `commandagent 0.1.28`（コミット `a5a7ccf5`）とローカルの Ollama モデル
`qwen3.6:27b-coding-nvfp4` で録画しました。サンプル目標から開始し、両方のモデル欄を
入力し、1 回の確認を経ています。最終判定は `full_success`、保証水準は `full` です。
試行回数: 1 回目（`a5a7ccf5`、failed、約 160 秒）は生成 README の例のためチェック C1 が
未実行、2 回目（`a5a7ccf5`、partial、81 秒）は生成 README に出力例が無く C3 が確認する
対象なし、3 回目（`a5a7ccf5`、full、gate pass、91 秒）を使用しました。メタデータの
再生速度: 15 回のフレーム停止 2.5, 1.8, 1.5, 3.0, 3.5, 1.2, 2.0, 1.4, 1.4, 1.4, 1.4,
2.0, 4.0, 3.0, 2.5 秒、GIF タイミング 8 fps、幅 1000、同じフレーム時間。91 秒の実行を
35.1 秒の GIF にしています。

GUI の **概要** は製品のランディングページです。**Goal → 実行前確認 →
計画・実装 → 検証・修復 → 検証済み結果または正直な失敗**の流れを示し、
local-first、実行前承認（Pre-flight Approval、Gate 1）、限定された書き込み、evidence、
[4 つの拡張レイヤー](docs/guide/ja/extensions.md)を説明してから、実データの
準備状態と active session を表示します。`/try/` で開始し、`/try/status/` で
実行中を確認し、`/try/history/` で履歴を探し、`/try/history/detail/` で終端
evidence を読みます。能力マップ／band と repository run 一覧は、それぞれ
**計測**と**リポジトリ実行記録**の担当ページに置きます。

撮影方法と `scripts/demo/` による再生成手順は[録画メモ](docs/assets/ux-demo.md)に
あります。同じ画面を順に追う[チュートリアル](docs/guide/ja/tutorial.md)も用意
しました。`commandagent --ux-demo` は完全オフラインの scripted walkthrough として
引き続き利用できます。プロバイダーには接続せず、provider-backed run ではありません。

## 機能

- **Minimal loop** — 直接的な反復コーディングループで、調査、編集、ツール実行、
  検証を進めます。
- **Step plan** — `--plan-steps`、`--plan-run`、`--run-plan` で YAML の
  ステッププランを作成または実行します。
- **UltraPlan run** — `--ultra-plan`、`--ultra-plan-run`、
  `--run-ultra-plan` で大きなゴールをフェーズに分割します。
- **タスクプロファイル** — `generic`、`nextjs`、`python-cli`、`data` の
  ガイダンスと検証契約を利用できます。
- **マルチプロバイダー** — Ollama または LM Studio でローカル実行するか、Gemini・
  OpenAI・Anthropic、または汎用の `openai-compatible` サーバー（OpenRouter の routing
  を含む）に接続できます。
- **検証と修復** — 申告された結果を確認してエビデンスを収集し、失敗を有界な
  修復ループへ戻します。
- **対話型 TUI** — 固定ステータスフッター、アクティビティスピナー、ストリーミング
  出力、入力キュー、Esc/Ctrl-C による割り込み、端末タイトルの phase 進捗、
  長時間コマンドの完了ベルを利用できます。

## Quickstart

これはローカルだけで動かす最短経路です。リモートのモデルプロバイダーには
何も送信しません。既定のインストール経路は Rust のツールチェーンを必要としません。

1. [Ollama をインストール](https://ollama.com/download)し、起動していることを
   確認します。
2. 手元のマシンに合うモデルを pull します。

   ```bash
   ollama pull "<your-model>"
   ```

3. ビルド済みの CommandAgent バイナリを 1 つの命令でインストールします。

   ```bash
   curl -fsSL https://raw.githubusercontent.com/Kewton/CommandAgent/main/scripts/install.sh | sh
   ```

   installer は SHA-256 チェックサムを検証し、`commandagent` を `~/.local/bin`
   へ配置します。そこが `PATH` に無ければ、installer が表示する案内に従って
   追加してください。先に script を確認する場合は、ダウンロードしてから
   `sh install.sh` を実行します。パイプで渡す script に option を渡すときは
   `sh -s --` の後に続けます（例: `... | sh -s -- --version <release> --prefix <dir>`）。
   ダウンロードした script には直接渡せます（`sh install.sh --version <release> --prefix <dir>`）。
   `--version` でリリースを選び、`--prefix` でインストール先を変更できます。

4. 信頼できるプロジェクトへ移動し、REPL を起動します。

   ```bash
   cd /path/to/your/project
   commandagent --provider ollama --model "<your-model>"
   ```

5. `commandagent>` で、依頼をスラッシュなしの平文として入力します。

   ```text
   commandagent> Create a CLI --pattern filter command
   ```

   CommandAgent は Gate 1 カードを表示しますが、まだ実行しません。依頼、書き込み
   範囲、許可される範囲、モデル、必須チェックを確認し、カードの `[y]` キー
   （プロンプトで `y`）またはカードに表示された正確なハッシュで確認します。

   ```text
   commandagent> /confirm sha256:<card-hash>
   ```

   `<card-hash>` はカード上の値に置き換えてください。`/confirm`（または `y`）が
   その内容を正確に確認済みとして保存し、実行を開始します。確認すると、GUI と同じ
   ツール許可範囲がこの実行に限り付与されます: workspace 内の読み取りと書き込み、
   および検証コマンド（`read,write,bash:verify`）。その他のコマンドは引き続き拒否
   され、狭い `--allow` が広がることはなく、`--yes` は従来どおりすべてを許可します。
   ヘッドレス実行は `--yes` も `--allow` も無ければ従来どおり拒否します。GUI と
   一致するのは許可範囲だけです: GUI は OS サンドボックスを必須にしますが、REPL の
   既定 `--sandbox auto` はサンドボックスの backend が使えないとき字句検査だけで
   続けます。検証コマンドはこの workspace 内のコードを実行します。

`<your-model>` はプレースホルダーであり、実際のモデル ID ではありません。
手元の `ollama list` に実在するモデルへ必ず置き換えてください。

CLI は次の順路で進めてください。各レイヤから次のレイヤへリンクしています。

1. [CLI 入門](docs/user/getting-started-cli.md) — provider、config、doctor と
   プロバイダ到達性チェック、最初の Gate 1 確認
2. [詳細チュートリアル](docs/guide/ja/tutorial.md) — 実際の画面で追う 20 分の
   ウォークスルー: 最初の REPL 依頼から Gate 1〜4、GUI Run 1 本
3. [CLI リファレンス](docs/guide/ja/cli-reference.md) — 全公開フラグ、既定値、
   排他関係

ほかの入口:

- [GUI 入門](docs/user/getting-started-gui.md) — セットアップ状態、サンプル
  Run、実行前承認（Pre-flight Approval、Gate 1）、分離された実行状況・履歴・
  結果ページ、コピー可能な作業ディレクトリ（既定ではセッションごとに分離され、
  `--execution-root` 配下で既存の相対ディレクトリを選ぶことも可能）
- [拡張](docs/guide/ja/extensions.md) — 4 レイヤー、pack/profile の供給、
  境界付き draft profile 登録、assurance 境界、非公開拡張からレビューまで。
  [供給ライフサイクル詳細](docs/user/gui-extensions.md)

## インストール

### 前提条件

| 要件 | 用途 |
| --- | --- |
| Rust 1.88 以降 | CommandAgent のソースビルド |
| Ollama（任意） | ローカルモデルの実行 |
| LM Studio（任意） | OpenAI 互換 API によるローカルモデルの実行 |
| 汎用 OpenAI 互換サーバー（任意） | ローカルまたはゲートウェイの OpenAI 互換 API による実行（OpenRouter の routing を含む） |
| `GEMINI_API_KEY`、`OPENAI_API_KEY`、または `ANTHROPIC_API_KEY`（任意） | Gemini、OpenAI、または Anthropic の実行 |
| Node.js と npm（任意） | インタラクションプローブの導入と実行 |
| Python 3（任意） | 評価ツールと Python 向けチェック |

### サポート対象プラットフォーム

配布済みバイナリは GitHub Releases から取得し、それ以外のターゲットはソースから
ビルドします。この一覧の正本は `scripts/install.sh` と
`.github/workflows/release.yml` で、サンドボックスの状態は
[SECURITY.md](SECURITY.md)と一致しています。

| プラットフォーム | ソースビルド | 配布済みバイナリ | OS サンドボックスのバックエンド |
| --- | --- | --- | --- |
| macOS（Apple Silicon） | 対応 | `aarch64-apple-darwin` | Seatbelt（`sandbox-exec`） |
| macOS（Intel） | 対応 | `x86_64-apple-darwin` | Seatbelt（`sandbox-exec`） |
| Linux（`x86_64`） | 対応 | `x86_64-unknown-linux-gnu`、`x86_64-unknown-linux-musl` | Landlock（kernel 5.13 以降） |
| Linux（`aarch64`） | 対応 | `aarch64-unknown-linux-musl` | Landlock（kernel 5.13 以降） |
| Windows | 非対応 | 未配布 | 利用不可（[WSL2](#windowswsl2) を参照） |

`scripts/install.sh` が配布済みバイナリを取得できるのは macOS（Apple Silicon・
Intel）と Linux（`x86_64`・`aarch64`）だけで、それ以外では `unsupported operating
system or architecture` で停止します。CI がビルド・公開するのは上記のターゲットの
みです。サンドボックスのバックエンドは実行開始時に判定し、Landlock の ABI1
（kernel 5.13）未満、入れ子のサンドボックスで Seatbelt が使えない場合、Windows
では `unavailable` と報告します。バックエンドごとの制約は
[SECURITY.md](SECURITY.md)を参照してください。

### リリース済みバイナリ

Rust ツールチェーンなしで macOS（Apple Silicon・Intel）または Linux
（`x86_64`・`aarch64`）に導入できます。

```bash
curl -fsSL https://raw.githubusercontent.com/Kewton/CommandAgent/main/scripts/install.sh | sh
# より安全な方法: ダウンロードして確認後 `sh install.sh` を実行
```

SHA-256 検証後 `~/.local/bin` に配置します（`--version`、`--prefix` で指定可能）。
パイプで渡す script に option を渡すときは `sh -s --` の後に続けます
（例: `... | sh -s -- --version <release> --prefix <dir>`）。ダウンロードした
script には直接渡せます（`sh install.sh --version <release> --prefix <dir>`）。
`--version` を省略すると最新の安定版を、安定版がまだ無い間は最新の
プレリリースを導入します。
リモートスクリプトのパイプ実行にはリスクがあります。`scripts/setup.sh` はバイナリ
取得ではなく、ソースビルドと開発環境の準備を行います。

### ソースからの導入

```bash
git clone https://github.com/Kewton/CommandAgent.git
cd CommandAgent
cargo install --path .
commandagent --help
```

前提条件の確認、インストール、任意のプロバイダー／プローブ設定を対話形式で
進めるには、`./scripts/setup.sh` を実行します。非対話の安全な既定値には
`--yes`、何も変更せず前提条件だけ確認するには `--check-only` を使います。

運用者向けの[管理 GUI](docs/user/gui-setup.md)は `./scripts/setup.sh --gui` でビルドと
起動前検査を準備できます。`--write-config --extension-root <dir>` を加えると、既存
config を上書きせず、非公開の拡張雛形と[業務 preset](docs/guide/ja/configuration.md#preset)
の例を作成します。

OpenAI、Gemini、Anthropic、LM Studio のサーバー認証、`openai-compatible` の認証情報は、
プロセス環境、続いてオプトインのユーザー共通 store `~/.commandagent/credentials.env`
（ディレクトリ `700`、ファイル `600`、本人所有の通常ファイル、symlink 不可）の順に
解決します。Gemini は当面アクティブなワークスペース直下の `.env` へもフォールバックしますが、
このフォールバックは非推奨です。store を編集したら CommandAgent（REPL と GUI サーバーを含む）を
起動し直してください。対話型の `./scripts/setup.sh` はキーをリポジトリの `.env` ではなく
ユーザー共通 store へ書き込みます。CommandAgent はログと投影出力から認証情報の値を秘匿します。

### Windows（WSL2）

Windows ネイティブのバイナリは配布していません。Windows では Ubuntu の
ディストリビューションを持つ [WSL2](https://learn.microsoft.com/windows/wsl/install) の
中で Linux 向けバイナリを実行します。

```bash
wsl --install -d Ubuntu
```

ディストリビューションの中で `scripts/install.sh` により配布済みバイナリを導入し、
`commandagent --doctor` でサンドボックスのバックエンドを確認します。Linux の OS
サンドボックスのバックエンドは Landlock で、kernel 5.13 未満では `unavailable` と
報告します（`uname -r` は WSL の kernel の版を表示します）。`--doctor` が利用不可と
報告する場合は Landlock のある kernel（5.13 以降）の WSL2 を使ってください。
バックエンドごとの制約は [SECURITY.md](SECURITY.md) を参照してください。

ワークスペースは `/mnt/c` ではなく、ディストリビューションのファイルシステム
（例: `~/projects`）に置きます。`/mnt/c` は Windows のドライブの mount なので、
ファイル操作が Windows との境界をまたぎ、Linux のファイルシステムに比べて遅くなります。

同じ WSL2 のディストリビューションの中で Ollama を動かすと、既定の
`http://localhost:11434` が `--ollama-host` の既定値と一致します。Windows 側の
Ollama を使う場合は、PowerShell で WSL2 から到達できるアドレスで待ち受けるよう
起動し（例: `$env:OLLAMA_HOST="0.0.0.0:11434"; ollama serve`）、
`--ollama-host http://<windows-host>:11434` で指定します。`0.0.0.0` で待ち受けると
Ollama がローカルネットワークに公開されるため、共有されたネットワークでは
アクセスを制限するかファイアウォールの規則を追加してください。既定の NAT
ネットワークでは Windows 側のアドレスは `/etc/resolv.conf` の nameserver として
表示されます。アドレスは WSL の起動のたびに変わることがあります。

## 使い方

ローカルモデルで対話型 REPL を開始します。

```bash
commandagent --provider ollama --model "<your-model>"
```

LM Studio サーバーから見えるモデルを使う場合:

```bash
lms server start
commandagent --provider lm-studio --model "<lm-studio-model-id>" \
  --lm-studio-host http://localhost:1234
```

REPL に入らず、minimal loop を1回実行します。

```bash
commandagent --provider ollama --model "<your-model>" \
  --prompt "Add a focused test for the parser edge case."
```

ステッププランを生成して実行します。

```bash
commandagent --provider ollama --model "<your-model>" \
  --plan-run --profile python-cli "Build a small JSON formatting CLI."
```

フェーズ分割された UltraPlan を生成して実行します。

```bash
commandagent --provider ollama --model "<your-model>" \
  --ultra-plan-run --profile nextjs "Build a small task board."
```

API キーを設定した後はリモートプロバイダーも利用できます。

```bash
export GEMINI_API_KEY="<your-api-key>"
commandagent --provider gemini --model "<gemini-model>" \
  --prompt "Review the current diff."

export OPENAI_API_KEY="<your-api-key>"
commandagent --provider openai --model "<openai-model>" \
  --prompt "Review the current diff."

export ANTHROPIC_API_KEY="<your-api-key>"
commandagent --provider anthropic --model "<claude-model>" \
  --prompt "Review the current diff."
```

REPL では、Run は必ず実行前承認（Pre-flight Approval、Gate 1）を通ります。依頼を
スラッシュなしの平文で入力し、Gate 1 カードを確認して、カードの `[y]` キー
（プロンプトで `y`）または表示された hash とともに `/confirm <hash>` を入力します。
確認すると、Quickstart で説明したとおり `read,write,bash:verify` がその実行に限り
付与され、狭い `--allow` が広がることはありません。次のコマンドは REPL でそのまま
動作し、状態の確認や TUI の操作を行うものです。

| コマンド | 用途 |
| --- | --- |
| `/help` | 利用できる全スラッシュコマンドを表示 |
| `/status` | 有効な設定と準備状況を表示 |
| `/runs` | 最近の実行と復旧可否を一覧表示 |
| `/exit` または `/quit` | TUI を終了 |

`/plan-run`、`/ultra-plan-run`、`/run-plan`、`/run-ultra-plan`、`/resume` の
ような実行のスラッシュコマンドは REPL では直接実行されず、常に Gate 1 の
案内を返します。直接実行するには、`commandagent` で対応する CLI の flag
`--plan-run`、`--ultra-plan-run`、`--run-plan`、`--run-ultra-plan` を使います。

CLI と REPL の全リファレンスは[ユーザーガイド](docs/guide/README.md)を参照して
ください。コントリビュータ向け契約、検証手順、歴史記録は
[ドキュメント一覧](docs/README.md)から参照できます。実行ファイルが常に正本です。
インストール済みバージョンの内容は
`commandagent --help` と `/help` で確認できます。

## 設定

名前付き preset は、次のいずれかの正規ファイルに保存できます。

- アクティブなワークスペースの `.commandagent/config.toml`
- ユーザーのホームディレクトリの `~/.commandagent/config.toml`

対応する `.anvil/config.toml` は旧形式のフォールバックとして引き続き利用できます。
CommandAgent はこれらのファイルを読み込みますが、ファイルや preset を**自動生成
しません**。新しい run、plan、repair、evidence は対応する `.commandagent/`
サブディレクトリを使い、既定の session state はプラットフォームの `commandagent`
state ディレクトリを使います。既存の `.anvil/` runtime 入力と `anvilminimal`
session state は移行期間中も読み取り可能なままです。

preset は `commandagent --preset <name>` で選択し、1 つの `extends` 親と
`${ENV_NAME}` 参照を利用できます。`--preset` を省略したときは、設定ファイルの
探索パスで最初に見つかるトップレベル `default_preset = "<name>"` が preset を選び、
`--no-preset` はその呼び出しで `default_preset` を無効にします。対応フィールドと
優先順位は[設定ガイド](docs/guide/ja/configuration.md)を参照してください。

## 開発とセキュリティ

リポジトリメンテナー向けの UAT、リリースビルド、symlink、ライブプロバイダー、
copy-validation の手順は
[docs/dev/repository-validation.md](docs/dev/repository-validation.md)に移しました。
Codex harness の詳細は [docs/codex-harness.md](docs/codex-harness.md)にあります。

CommandAgent は信頼できるワークスペースとゴールでの利用を想定しています。
`--yes` を使う場合や、未確認のプロジェクトコードを実行する場合は、事前に
[SECURITY.md](SECURITY.md)を読んでください。

## ライセンス

CommandAgent は [MIT License](LICENSE) でライセンスされています。
