# CLI リファレンス

[English](../en/cli-reference.md) | [ガイド目次](../README.md)

`commandagent [OPTIONS] [GOAL]...` は、アクションを選ばなければ対話型 TUI を起動します。
末尾のゴールは最後の引数列として集約されるため、複数の単語を引用符なしでも指定できます。
インストール済みバイナリのバージョンがこのチェックアウトと異なる場合は、
`commandagent --help` の表示を正としてください。

## 呼び出し方

直接コマンドを実行するにはアクション選択フラグを 1 つ使い、TUI を使う場合はすべて省略します。
アクション選択フラグは `--workflow`、`--prompt`、`--plan-steps`、`--plan-run`、`--run-plan`、
`--ultra-plan`、`--ultra-plan-run`、`--run-ultra-plan`、
`--validate-plan`、`--setup-interaction-probe`、`--runs`、`--ux-demo`、`--model-probe`、
`--doctor`、`--operator-check`、`--extensions` です。
オフライン pack アクションの `--packs`、`--pack-verify`、`--pack-pin`、生成アクションの
`--completions` と `--generate-man`、設定アクションの `--init` と `--init-config`、委譲された manifest
アクションの `--validate-manifest` と `--init-profile` も、help の
`Actions (use one)` グループに表示します。help では `Quick Start` グループを最初に、
続いて `Actions (use one)` グループを表示します。相互排他の action contract を組み合わせると、Clap が
構文解析中に拒否するものと、構文解析後の解決済み設定が拒否するものがあります。詳細は
[排他関係と組み合わせ](#排他関係と組み合わせ)を参照してください。

Clap が生成する `-h`/`--help` と `-V`/`--version` は、以下のアプリケーション固有の
74 フラグには含めません。非表示の `--completion-contract-json <PATH>` は内部連携用であり、
公開ユーザーフラグではありません。非表示の `--step-wall-clock-cap-secs <SECONDS>` は
[構成](configuration.md#環境変数)に書かれた stage ごとの壁時計上限を設定し、preset の
`step_wall_clock_cap_secs` と `COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS` も同じ値を設定します。
非表示の `--bash-timeout-secs <SECONDS>` は model の Bash command 1 回の時間上限を
設定します（既定 180。flag の次に `COMMANDAGENT_BASH_TIMEOUT_SECS`、preset の
`bash_timeout_secs` の順です）。step の上限と違い、0・負数・数値でない値は 3 つの
どの指定でもエラーです。詳しくは[構成](configuration.md#環境変数)を参照してください。
同様に非表示の `--stream-idle-timeout-secs <SECS>` と
`--stream-total-timeout-secs <SECS>` は stream の手番だけを制限します（[stream の手番の期限](#stream-の手番の期限) を参照）。
実在するフラグで preset からも設定できますが、公開フラグ数には数えません。

## オプションの順序と `--`

オプションはすべてゴールより前に書いてください。ゴールは残りの単語をすべて受け取るため、
最初のゴール語より後ろに書いた既知のオプション（`-h`、`-V` を含む）はゴールの文章になってしまいます。
CommandAgent はこれを適用せずに拒否します。run を始める前に exit `2` で終了し、
provider 呼び出し、run ディレクトリ、run summary はいずれも発生しません。
`--doctor foo --offline` のように、他のアクションの後ろに余分な単語がある場合も同じです。

```bash
# 拒否: --offline がゴールより後ろにあります。
commandagent --plan-run "add a CLI" --offline

# 正しい順序。
commandagent --offline --plan-run "add a CLI"
```

`--` より後ろは、オプションのように見えてもすべてゴールの文章です。

```bash
commandagent --plan-run -- add a --yes flag to the tool
```

引用符で 1 つにまとめたゴール内のオプション風の文字列や、このプログラムのオプションではない単語
（`--pattern`、`-p 4003` など）は、ゴールの文章として受け付けます。`-` で*始まる*ゴールには `--` が必要です。

## フラグ一覧

`commandagent --help` は、以下の見出しの順にすべての公開フラグを表示します。`commandagent -h` は `Quick Start` と `Actions (use one)` の基本フラグだけを表示し、末尾に `commandagent --help` を使う案内を出します。

### Quick Start

| フラグ | 引数 | 省略時の既定値 | 説明 | 関連項目 |
| --- | --- | --- | --- | --- |
| `--provider` | `<PROVIDER>`: `ollama`、`lm-studio`、`openai`、`gemini`、`anthropic`、`openai-compatible` | `ollama` | 実行プロバイダを選びます。 | [プロバイダ](providers.md) |
| `--model` | `<MODEL>` | `qwen3.6:27b-coding-nvfp4` | 実行モデル ID を設定します。 | [プロバイダ](providers.md) |
| `--preset` | `<PRESET>` | なし | 設定ファイルから組み立てた名前付き `[preset.<name>]` を選びます。 | [Preset](configuration.md#preset) |
| `--no-preset` | なし | オフ | この呼び出しでは `default_preset` とそれが指す preset を無視します。`--preset` と排他です。 | [Preset](configuration.md#preset) |

### Actions (use one)

| フラグ | 引数 | 省略時の既定値 | 説明 | 関連項目 |
| --- | --- | --- | --- | --- |
| `--init` | なし | オフ | ローカルプロバイダを検出するか API キーを設定する対話型の初回セットアップウィザードを実行し、既存ファイルを上書きせずに設定を書きます。 | [設定雛形](#設定雛形) |
| `--doctor` | なし | オフ | 設定ファイル、プロバイダ readiness、interaction probe、ローカル環境を診断します。設定されたプロバイダによっては、そのホストへ到達確認を行います（例: OpenAI の /v1/models または Responses、Ollama、LM Studio）。API キーがない確認は試行しません。 | [スラッシュ `/doctor`](slash-commands.md#コマンド一覧) |
| `--prompt` | `<PROMPT>` | なし | TUI に入らず、minimal loop の Run をこの prompt で 1 件実行します。 | [例](#例) |
| `--extensions` | なし | オフ | extension root 配下の profile、overlay、pack、利用可否の理由、journal の最終記録を一覧表示します。 | [排他関係](#排他関係と組み合わせ) |
| `--packs` | なし | オフ | compatible な承認済み固定ルールパック（Pinned Rule Pack）と `--extension-root` 配下の conformant な pack を供給元付きで一覧表示します。`--profile` と `--intent` が必要です。 | [排他関係](#排他関係と組み合わせ) |
| `--pack-verify` | `<DIR>` | なし | 1 個の pack directory を strict conformance 検査し、`pack_conformance` と同じ JSON report を表示します。 | [排他関係](#排他関係と組み合わせ) |
| `--pack-pin` | `<DIR>` | なし | green conformance 後に `pack.sha256` を作成し、同一 pin は変更せず、古い pin は拒否します。 | [排他関係](#排他関係と組み合わせ) |
| `--workflow` | `<PATH>` | なし | 宣言的な workflow-circle 定義を実行します。`--intent` とは排他です。 | [例](#例) |
| `--plan-steps` | なし | オフ | 末尾のゴールに対する step plan を生成して保存します。 | [排他関係と組み合わせ](#排他関係と組み合わせ) |
| `--plan-run` | なし | オフ | 末尾のゴールから step plan を生成して実行します。 | [排他関係と組み合わせ](#排他関係と組み合わせ) |
| `--run-plan` | `<RUN_PLAN>` パス | なし | 既存の step plan YAML ファイルを実行します。 | [排他関係と組み合わせ](#排他関係と組み合わせ) |
| `--ultra-plan` | なし | オフ | 末尾のゴールに対する UltraPlan を生成して保存します。 | [排他関係と組み合わせ](#排他関係と組み合わせ) |
| `--ultra-plan-run` | なし | オフ | 末尾のゴールから UltraPlan を生成して実行します。 | [排他関係と組み合わせ](#排他関係と組み合わせ) |
| `--run-ultra-plan` | `<RUN_ULTRA_PLAN>` パス | なし | 既存の UltraPlan YAML ファイルを実行します。 | [排他関係と組み合わせ](#排他関係と組み合わせ) |
| `--validate-plan` | `<PATH>` | なし | step-plan または UltraPlan YAML を実行せずに検証し、エラーには行番号と列番号を表示します。 | [Plan YAML の編集](plan-yaml.md) |
| `--setup-interaction-probe` | なし | オフ | 管理対象の Playwright interaction probe をインストールまたは検証します。 | [Probe 利用不可](troubleshooting.md#preflight-interaction-probe-unavailable) |
| `--runs` | 任意の `<ID>` | オフ | プロバイダクライアントを作らず、最近の Run 一覧または ID 指定した 1 件の Run を表示します。 | [スラッシュ `/runs`](slash-commands.md#コマンド一覧) |
| `--ux-demo` | なし | オフ | オフラインのプレゼンテーション UX デモを実行します。 | [排他関係と組み合わせ](#排他関係と組み合わせ) |
| `--model-probe` | なし | オフ | 限定的なモデル動作プローブ一式を実行します。 | [モデルプローブ](model-probe.md) |
| `--operator-check` | なし | オフ | provider を呼ばず、何も残さずに、この設定で非対話の `--prompt` Run の受理が管理ポリシー（Admin Policy）の宣言（管理ポリシーディレクトリ = operator root、固定カスタムツール = profile tools、structured stages、費用上限 = run budget）を受け付けるかを確かめ、pin の値を表示します。隔離の probe は、システムの一時ディレクトリの下に一時領域を作って消し、loopback の socket を持ち、sandbox の中で子プロセスを起動します。すべての検査が通れば exit 0、1 つでも通らなければ 1 です。 | [operator root を run なしで確かめる](profile-tools.md#run-なしで-operator-root-を確かめる) |
| `--completions` | `<SHELL>`: `bash`、`elvish`、`fish`、`powershell`、`zsh` | なし | 現在の Clap 定義から補完スクリプトを生成し、stdout に出力します。 | [シェル補完と man ページ](#シェル補完と-man-ページ) |
| `--generate-man` | なし | オフ | 現在の Clap 定義から `commandagent(1)` man ページを生成し、stdout に出力します。 | [シェル補完と man ページ](#シェル補完と-man-ページ) |
| `--init-config` | なし | オフ | 既存ファイルを上書きせず、雛形から `.commandagent/config.toml` を作成します。 | [設定雛形](#設定雛形) |
| `--validate-manifest` | `<PATH>` | なし | 外部 profile manifest を実行せずに検証します。 | [Manifest v2](../../dev/profile-manifest.md) |
| `--init-profile` | `<ID>` | なし | `--extension-root` 配下に draft profile manifest を初期化します。 | [Manifest v2](../../dev/profile-manifest.md) |

### Models and Providers

| フラグ | 引数 | 省略時の既定値 | 説明 | 関連項目 |
| --- | --- | --- | --- | --- |
| `--context-budget` | `<CONTEXT_BUDGET>` 整数 | `65536` | 会話を圧縮する概算コンテキスト予算を設定します。 | [重要な解決後の既定値](#重要な解決後の既定値) |
| `--api` | `<chat-completions\|responses>` | `chat-completions` | OpenAI互換API面を明示選択します。モデル名から暗黙選択しません。 | [preset](configuration.md#preset) |
| `--tool-protocol` | `<native\|text>` | プロバイダ能力の既定値 | native function tools または既存text/XML tool protocolを明示選択します。 | [preset](configuration.md#preset) |
| `--planner-model` | `<PLANNER_MODEL>` | プロバイダが同じなら実行モデル | planner モデル ID を設定します。planner と実行のプロバイダが異なる場合は必須です。 | [プロバイダの役割](providers.md#プロバイダ対応表) |
| `--planner-provider` | `<PLANNER_PROVIDER>`: `ollama`、`lm-studio`、`openai`、`gemini`、`anthropic`、`openai-compatible` | 実行プロバイダ | planner プロバイダを選びます。 | [プロバイダの役割](providers.md#プロバイダ対応表) |
| `--ollama-host` | `<OLLAMA_HOST>` URL | `http://localhost:11434` | CommandAgent が使う Ollama サーバーのベース URL を設定します。preset の ollama_host を上書きします。 | [Ollama のホスト](providers.md#ollama-のホストとモデル) |
| `--think` | `[=<true\|false\|low\|medium\|high>]` | 省略 | Ollama を使うすべての役割で thinking を有効化します。単独指定は `true`、明示値には `--think=high` のように `=` が必要です。 | [Ollama thinking](providers.md#ollama-thinking) |
| `--lm-studio-host` | `<LM_STUDIO_HOST>` URL | `http://localhost:1234` | LM StudioのベースURLを設定します。末尾の任意の`/v1`は正規化します。 | [LM Studioのサーバー](providers.md#lm-studio-のサーバーとモデル) |
| `--num-predict` | `<NUM_PREDICT>` 整数 | `8192` | プロバイダへ要求する最大出力トークン数を設定します。 | [重要な解決後の既定値](#重要な解決後の既定値) |
| `--max-iterations` | `<MAX_ITERATIONS>` 整数 | `12` | minimal loop の反復予算を設定します。 | [重要な解決後の既定値](#重要な解決後の既定値) |
| `--chat-timeout-secs` | `<CHAT_TIMEOUT_SECS>` 整数 | いずれかの役割が Ollama または LM Studio なら `600`、それ以外は `180` | プロバイダ呼び出しの接続およびリクエスト全体のタイムアウトを設定します。 | [重要な解決後の既定値](#重要な解決後の既定値) |
| `--chat-retries` | `<CHAT_RETRIES>` 整数 | `1` | 最初のプロバイダ試行後の再試行回数を設定します。 | [Cold-start 待機](providers.md#オンデマンド-backend-の-cold-start-待機) |
| `--base-url` | `<URL>` | なし | 汎用 OpenAI 互換プロバイダの base URL を設定します。末尾の `/v1` は正規化されます。 | [汎用 OpenAI 互換 server](providers.md#汎用-openai-互換-server) |
| `--api-key-env` | `<NAME>` | なし | OpenAI 互換 bearer token を読み取る、このプロセスの環境変数名を設定します。 | [汎用 OpenAI 互換 server](providers.md#汎用-openai-互換-server) |

### Planning and Verification

| フラグ | 引数 | 省略時の既定値 | 説明 | 関連項目 |
| --- | --- | --- | --- | --- |
| `--pack` | `<ID@VERSION>` | preset の `pack`、その後なし | exact version の固定ルールパック（Pinned Rule Pack）を有効化します。preset と矛盾する pack は Run 前に拒否します。 | [Pack 選択](configuration.md#pack-選択) |
| `--pack-hash` | `<SHA256>` | 検証済み `pack.sha256` | 選択 pack の exact-byte hash を固定します。`--pack` が必要です。 | [Pack 選択](configuration.md#pack-選択) |
| `--extension-root` | `<DIR>` | トップレベル `extension_root`、その後なし | ローカルの固定ルールパック（Pinned Rule Pack）と `profiles/<id>/manifest.toml` の draft profile（スタックプリセット = Stack Preset）を読み込みます。外部 profile は draft に強制され exact-byte hash で固定されます。 | [Pack 選択](configuration.md#pack-選択) |
| `--prompt-layout` | `<stable\|legacy>` | `legacy` | A/B 測定用のプロンプトセクション順序を選びます。 | [解決の優先順位](configuration.md#解決の優先順位) |
| `--plan-preset` | `<profile\|none>` | 通常は `none`。明示的な `data` の fix/investigate では `profile` | planner 層の UltraPlan preset 選択を上書きします。`data/fix` は F1–F3 ステップを合成でき、`nextjs/fix` は none 相当のままです。 | [解決の優先順位](configuration.md#解決の優先順位) |
| `--intent` | `<create\|fix\|investigate>` | ゴールから推論 | ゴールに基づく解決ではなく intent を固定します。 | [例](#例) |
| `--request-pattern` | `<off\|jev>` | オフ | direct の `--prompt` の依頼を TypeSafe jev（鍵は JEV_API_KEY）で判定し、依頼の進め方の案内を足します。既定はオフです。 | [設定](configuration.md#トップレベルキー) |
| `--origin` | `<PATH>` | なし | `--workflow` に、既存の失敗した origin run のワークスペースを渡します。 | [例](#例) |
| `--profile` | `<PROFILE>` | 推論後に `generic` | スタックプリセット（Stack Preset、profile）として、組み込み profile または外部 draft ID を選びます。外部 ID には `profiles/<id>/manifest.toml` を宣言する extension root が必要です。 | [プロファイル推論](slash-commands.md#プロファイル推論) |
| `--style` | `<STYLE>` | `default` | plan の表示／生成スタイルを渡します。 | [インラインフラグ](slash-commands.md#インラインフラグ) |
| `--recovery-plan-auto-runs` | `<0..20>` 整数 | `0` | 直接 action、対応する REPL command、resume の UltraPlan 実行失敗後、検証済み Recovery Plan を最大この回数だけ実行します。初回実行は含まず、Plan 総実行数は最大 `1 + N`、`0` は手動 Recovery を維持します。 | [Plan YAML](plan-yaml.md) |
| `--verify-cmd` | `<COMMAND>`（反復指定可） | なし | 検証コマンドを宣言します。合格は指定コマンドが最終ツリーで通ったことだけを示し、そのコマンドの強さを保証しません。 | [Preset](configuration.md#preset) |

`--verify-cmd`（反復指定可）と preset の `verify_commands` は起動時に正規化した
検証コマンドを宣言します。合格はそのコマンドが最終ツリーで通ったことだけを示し、
任意のコマンドは承認済みとして信頼されます。各コマンドの制限は 120 秒で、既存の
検証環境とサンドボックスで実行されます。`--sandbox auto` で OS backend が使えない
ときは隔離されずに実行されます。宣言中は明示的な非 generic profile、fix/investigate、
plan/resume action、REPL の `/profile` は拒否されます。直接 action には Gate 1 の
確認画面がないため baseline は起動時に実行され、REPL の baseline は Gate 1 承認後に
実行されます。テスト数を読めない既知の test runner は cannot be checked として記録し、
full にはなりません。

この版では、宣言したコマンドが合格しても `full` にはなりません。既存のテストの削除や
弱体化を見つける確認がまだ無いためです。assurance は `reduced` のままです（対話型アプリを
作る UltraPlan の実行で、静的な確認だけのときは `static`）。終了コード 0 は、宣言した
コマンドがすべて 0 で終わったことを示し、変更の受入を意味しません。`release_ready` は
`assurance` が `full` のときだけ表示します。`--ultra-plan-run` の成功した `reduced`／
`static` の実行は `Release quality completion: not_checked` と
`next_action: "run_acceptance_or_review_changes"` を報告し、`release_ready` と `none`
にはなりません。宣言したコマンドが失敗した場合は終了コード 1 で、`release_ready` だった
場合は `failed` を報告します（成功した先行コマンドで既に下げられた `not_checked` などの
値はそのままです）。`next_action` は `fix_command_failure` のままです。
[Headless runs](../../user/headless.md) を参照してください。

### Workspace and State

| フラグ | 引数 | 省略時の既定値 | 説明 | 関連項目 |
| --- | --- | --- | --- | --- |
| `--yes` | なし | オフ | 全ツールを許可し、再開確認を省略します。認識された Bash 書き込みは引き続き workspace 内に制限されます。使用中ポートの所有プロセスを自動終了することはありません。初回セットアップの質問を表示しません。`--yes` を付けないターミナルでの最初の素の起動では、これまでどおり尋ねます。信頼できるワークスペースでのみ使ってください。 | [使用中ポート](troubleshooting.md#preflight-port-n-is-busy) |
| `--allow` | `<read\|write\|bash:verify>` | 従来の read 許可と変更ごとの承認 | 選択したツールクラスだけを許可します。read、write、bash:verify は反復指定またはカンマ区切りにできます。選択した変更は自動承認され、省略したクラスは拒否されます。 | [セキュリティモデル](../../../SECURITY.md) |
| `--resume` | `<RESUME>` | なし | 直接 `--prompt` 実行で、指定した保存済み minimal-loop セッションを読み込みます。 | [セッションオプション](#排他関係と組み合わせ) |
| `--offline` | なし | オフ | runtime の依存関係セットアップと、npm/pnpm/yarn/cargo install、curl、wget を含む Bash コマンドを、字句検査で常に拒否します。`--sandbox` が OS の backend を適用するときは、サンドボックス内のコマンドの外向きのネットワーク接続も OS が拒否します（macOS は loopback（TCP と UDP）と unix socket だけを許可します。Linux は Landlock ABI4（kernel 6.7）以上が要り、そのとき dev server の port への TCP だけを許可して UDP は制限しません。ABI4 未満では backend が適用されてもネットワークは閉じず、字句検査だけが働きます）。backend が使えないときも字句検査だけが働きます。provider/API 要求と `--offline` でない run には影響しません。 | [OS 書き込み・読み取り・ネットワークサンドボックス](#os-書き込み読み取りネットワークサンドボックス) |
| `--sandbox` | `<auto\|required\|off>` | `auto` | モデルの Bash ツール・検証・受け入れコマンド・依存関係セットアップに対する OS レベルの書き込み・読み取り・（`--offline` のとき）ネットワークのサンドボックスを選びます。`auto` は backend が使えれば適用し、使えなければ字句検査だけで続けます。`required` は backend が使えないときに対象コマンドを失敗させます。`off` は今までの挙動を保ちます。 | [OS 書き込み・読み取り・ネットワークサンドボックス](#os-書き込み読み取りネットワークサンドボックス) |
| `--workspace-scope` | `<container>` | workspace の検査 | 使い捨て container 用に Bash・Read・Write・Edit の workspace のパス検査を緩めます。相対パスの起点は `--cwd` のまま、`..` と workspace の外の絶対パスを許します。資格情報ファイル、`/proc` の環境パス、記録・状態、破壊的なコマンド、`--allow`、`--offline`、profile ツールの隔離は残ります。検証コマンドは OS サンドボックス適用時に書き込みの制限を保ちます。`--sandbox required`・`COMMANDAGENT_RUN_BUDGET`・workspace と同じか上の state dir とは併用できません。proxy と package-index の変数（`http_proxy`・`https_proxy`・`no_proxy`、その大文字の名前、`PIP_*`・`UV_*`）は子コマンドへ渡します。`--offline` の時は proxy の変数を渡しません。使い捨て container の中でだけ使ってください。 | [Container workspace scope](#container-workspace-scope) |
| `--trace` | なし | オフ | active run の `trace/` directory に scrub 済み provider exchange を opt-in 保存します。 | [トラブルシューティング](troubleshooting.md) |
| `--state-dir` | `<STATE_DIR>` パス | `$XDG_STATE_HOME/commandagent`、なければ `~/.local/state/commandagent` | 保存セッションと REPL 履歴の格納先を上書きします。既定 loader は旧 `anvilminimal` fallback を維持します。 | [パス](configuration.md#設定ファイルの探索パス) |
| `--cwd` | `<CWD>` パス | 現在のディレクトリ | 設定探索と実行の前に、アクティブなワークスペースを設定して正規化します。 | [パス](configuration.md#設定ファイルの探索パス) |
| `--fresh-session` | なし | オフ | 直接 `--prompt` 実行で `--resume` を無視し、新しいセッションを作ります。 | [セッションオプション](#排他関係と組み合わせ) |

### Display

| フラグ | 引数 | 省略時の既定値 | 説明 | 関連項目 |
| --- | --- | --- | --- | --- |
| `--lang` | `<en\|ja>` | `LC_ALL`／`LC_MESSAGES`／`LANG`、なければ `en` | CLI の実行前承認（Pre-flight Approval、Gate 1）確認カードの言語（en または ja）を選びます。優先順位: このフラグ > トップレベル `lang` > `LC_ALL`／`LC_MESSAGES`／`LANG` > 既定 `en`（`ja*` ロケールでは `ja`）。 | [トップレベルキー](configuration.md#トップレベルキー) |
| `--events` | なし | オフ | 選択した `--runs <ID>` の event timeline を表示します。 | [トラブルシューティング](troubleshooting.md) |
| `--filter` | `<phase\|tool\|provider>` | なし | `--events` を 1 つの event family に絞ります。 | [トラブルシューティング](troubleshooting.md) |
| `--json` | なし | オフ | `--doctor`、`--extensions`、`--runs`、または `--operator-check` の出力を安定した機械可読 JSON として表示します。 | [スラッシュ `/doctor`](slash-commands.md#コマンド一覧) |
| `--quiet` | なし | オフ（`narration = "normal"`） | プレゼンテーションのナレーションを抑制します。 | [トップレベルキー](configuration.md#トップレベルキー) |
| `--summary-json` | なし | オフ | stdout 最終行へ機械可読な終端runサマリを1件追加します。省略時は既存stdout bytesを維持します。 | [Headless execution](../../user/headless.md) |
| `--stream` | `<on\|off>` | TUI ではオン、直接アクションではオフ | プロバイダ出力をストリームで運び、stdin と stdout の両方が対話型 TTY で可視チャンクを描画できる場面では executor と repair のチャンクを描画します（planner の機械形式出力は表示しません）。明示的な `on` は、何も描画しない場面でも `openai-compatible` の輸送をストリームにします。 | [トップレベルキー](configuration.md#トップレベルキー) |
| `--footer` | `<on\|off>` | `on` | 固定 TUI フッターを制御します。off でもスクロールバックの breadcrumb は残ります。 | [フッターの問題](troubleshooting.md#フッター描画の問題) |
| `--no-footer` | なし | オフ | 固定 TUI フッターを無効にします。効果は `--footer off` と同じです。 | [フッターの問題](troubleshooting.md#フッター描画の問題) |

## シェルに渡す文字列

Bash ツールのパスの検査は、次のツールがシェルに渡すコマンドの文字列を読み、その中の静的なパスを検査します。

| 種類 | ツール |
| --- | --- |
| 文字列が必ずシェルで実行される | `eval`、`trap` の動作、`watch` |
| オプションの値だけがシェルで実行される | 各シェルの `-c`、`su`・`flock`・`script` の `-c`、`npx` と `npm exec` の `-c` |
| 後ろに続く語がコマンドとして実行される | `find -exec`、`xargs`、`parallel`、`npx`、`npm exec`、`timeout`・`nice` などの前置きのコマンド。そのコマンドに上の 2 つの規則を適用します |

- workspace の外に出るパスは拒否します。相対パスは、ツールの前の `cd` と文字列の中の `cd` で移り得るすべてのフォルダーから判定します。行き先の分からない `cd` の後の相対パスは拒否します。その場合は、同じコマンドを直接渡したときと同じく、`make` のターゲット名のようなパスでない引数も拒否します。
- 1 つのコマンドで読むのは、入れ子 4 段まで、文字列 64 個まで、ツールの読み取り 1024 回までです。これを超えるコマンドと、読み取れない文字列を含むコマンドは拒否します。
- 検査が知らないオプションの後ろの語は、文字列としても読みます。
- コマンドの最初の語の前か位置に、変数・既定値・コマンド置換があるときは、そのコマンド 1 つの中で、シェルが実行し得る次のものも読みます。
  - その語の後ろに続く語
  - コマンド自身が名前を書いているときは、その名前を語の位置に書き出したコマンド。名前の書き方は、既定値（`${X:-eval}`・`${X:=eval}`）、固定の文字の代入や配列、置換の中の `echo`・`printf`・`which`・`command -v`・`type -p`、置換の中の `cat` に渡す here-document・here-string です。これらの値と前後の文字は、つないで 1 つの名前にもします。
  - 直後の `-c` の値（シェルの文字列として読みます）。ただし、次のときは読みません。語の中の名前が Python・`jq`・検索ツール・SQL クライアントを指すとき。語が `git` を指すとき（変数名が `GIT`・`GIT_BIN`、または既定値・置換が `git` を書く）。コマンドがその語に書く値のすべてが、これらのプログラムを指すとき。変数名が `SSH`・`DOCKER`・`PODMAN`・`KUBECTL` のとき（この 4 つは、オプションの値の後ろの語も探しません）。
- ほかのプログラムが受け取る `-c` の値でも、シェルの読み方で workspace の外に出るパスを名指すときは拒否します。この読み取りの上限（候補の合計 1 MiB、コマンドの語 4,096 個）を超えるコマンドは拒否します。
- 拒否の文にはそのパスを示します。

残る限界（種類別）:

- 設定の値として渡す文字列（バージョン管理の設定、`make` の変数、転送ツールのオプション）
- 別のマシンや container 向けの文字列（`ssh`、`docker exec`）
- 別の言語のプログラム（`python3 -c`、`node -e`、`awk`）
- 標準入力やヒアドキュメントを読むシェル
- 変数やコマンド置換を含む語（固定された部分だけで workspace の外に出る場合は除く）。置換の中のコマンドが読むパスも、この語に含まれます
- シェルのオプションで変わる照合
- 最初の語が実行時にしか分からないコマンドのうち、次のもの
  - コマンドの外から来る値（環境変数など）。コマンドには書かれていません。
  - 実行して初めて決まる値。ループ・`read`・`+=`・位置パラメーター、代入でほかの変数や置換が与える値です。
  - 値を変えたり別の方法で組み立てたりした名前（`${X#…}`・`${X%…}`・`${X/…}`、`${X:0}` の切り出し、`${!V}` の間接参照、`printf -v` の代入、`printf` の書式やほかのエスケープ、ほかの出力コマンド、ファイルも読む `cat`）と、配列の 2 番目以降の要素。複数の値を持つ変数をつなぐときは、すべての組み合わせは試しません。
  - 実行時の値の中にだけあるもの。ツール・オプション・語（`sh -c` を持つ変数）と、そのプログラムが直後の `-c` 以外の形で受け取る文字列（`eval` や `trap` のような受け取り方）です。
  - 上の規則で読まないとした `-c` の値
  - そのようなコマンドが変えるフォルダー（後ろに続くコマンドの判定には使いません）
- 表にないツール（ほかの検査だけを受けます）
- 文字列を自分で別のフォルダーから始めるツール（`su` のログインシェル、`find -execdir`）は、コマンドのフォルダーから判定します
- `eval` の文字列が変えるフォルダーや変数は、後ろに続くコマンドの判定には使いません

シェルが実行するスクリプトのファイルは、この文字列に当たりません。字句検査は層の 1 つで、完全な sandbox ではありません。`--workspace-scope container` でも、引用した文字列をシェルに渡すコマンドは緩めないため、文字列が workspace の外に出るときは、上の限界の範囲で、この検査が拒否します。

## OS 書き込み・読み取り・ネットワークサンドボックス

フラグ `--sandbox auto|required|off`（既定 `auto`）は、モデルの Bash ツール・検証・受け入れコマンド・依存関係セットアップ（Python の `sh -c` と `npm install`）に対する OS レベルの書き込みサンドボックスと、home の資格情報の読み取りサンドボックス、`--offline` のときのネットワークのサンドボックスを制御します。字句検査は先に働き、サンドボックスは字句検査から見えない書き込み・読み取り・（`--offline` のとき）ネットワークを閉じ込めます。

- **OS が閉じるもの（backend が使えるとき）：** コマンドやスクリプトの中の書き込み — `sh -c 'cp ...'`、`eval`、`xargs`、`find -exec`、インタープリタの `open(..., 'w')`、`dd of=`、`sed -i`、`setup.py` や npm の lifecycle script のようなインストール時のスクリプト — と、workspace の外の inode への hardlink です。書き込めるのは、workspace・run の一時ディレクトリ・既知の依存キャッシュ・`/dev/null` などのデバイスだけです。
- **読み取りの隔離：** home の秘密の場所（`.ssh`・`.aws`・`.gnupg`・`.netrc`・`.git-credentials`・`.npmrc`・`.pypirc`・`.docker/config.json`・`.kube`・`.config/gh`・`.config/gcloud`）の読み取りを拒否し、macOS では #501 の規則に当たる workspace の資格情報も拒否します。厳密な dotenv テンプレート（`.env.example`・`.env.sample`・`.env.template`）は読めます。これにより、秘密でない名前の symlink 経由、`BASH_ENV` のような環境変数で名指す形、インタープリタが実行時に組み立てた名前が拒否一覧の名前そのものを指す場合など、字句検査から見えない読み取りを閉じます。Linux では home の秘密の場所だけを拒否するため、秘密でない名前の symlink 経由の workspace の資格情報は読み取りの隔離では閉じません。home の npm の設定を拒否するため、private registry の `~/.npmrc` を読む `npm` は Bash の中で失敗します。Linux は拒否リストをコマンドの起動ごとに読み取り許可リストへ展開し直すため、起動の後にできた場所はそのコマンドの中では読めません（`ls /`・`ls $HOME`・`echo $HOME/*` は意図どおり失敗します）。書き込みの許可の場所（たとえば workspace）が home そのものか home の秘密の場所の祖先のときは、書き込みの許可がその秘密の場所の下位も読ませるため読み取りでは閉じられず、status は適用と偽らず「読み取りの隔離が効かない」と記録します。HOME が空のときも同じです。
- **ネットワーク（`--offline` のときだけ）：** backend が適用されているとき、`--offline` の run は外向きの接続を OS が拒否するため、字句検査が名指しできない任意のプログラム（`python -c "urllib..."`、`node -e "fetch(...)"`）はネットワークに出られません。macOS は loopback（TCP と UDP）と unix socket 以外のネットワーク操作をすべて拒否します。Linux（Landlock ABI4、kernel 6.7）は run の dev server の port 以外の TCP の connect をすべて拒否します。Landlock は port しか区別しないため同じ port の外部ホストへは通り、UDP は制限できません。dev server の port が goal からも profile からも取れないときは、Linux は localhost を含めてすべての TCP の connect を拒否します。Landlock の TCP の規則が Multipath TCP（MPTCP、`IPPROTO_MPTCP`）の socket の connect にも効くかは kernel によって異なり、効かない kernel では MPTCP の connect が通ります（UDP と同じ種類の限界です。CI は観測した結果を `issue672/mptcp` の probe の verdict として記録します）。ABI4 未満ではネットワークを閉じ込めません（`bash_sandbox_status` の reason にそう書きます）。`--offline` でない run のネットワークは変わりません。
- **字句検査だけのもの：** backend が使えないときの全コマンドです。`--yes`・`--allow bash:verify`・`--offline` は、それ自体では間接的な書き込みや home の秘密の読み取りを閉じません。適用されたサンドボックスだけが閉じます。`--allow bash:verify` はコマンドを分類で通すだけなので、そのコマンドが呼ぶスクリプトの中身を制限するのはサンドボックスだけです。`auto` で backend が使えないときは依存関係セットアップもこれまでどおり隔離の外で動き、status が未適用と記録します。`required` では正直に失敗します。
- **モード：** `auto` は backend が使えれば適用し、使えなければ起動時に一度警告し、`applied=false` と理由つきの `bash_sandbox_status` を記録して字句検査だけで続けます。`required` は Bash と検証コマンドを `bash_sandbox_unavailable` で失敗させます。`off` は今までの挙動を保ちます。読み取りの隔離は同じイベントの `reason` で報告します（適用中は read isolation を名指し、完全に閉じている場合は空です）。macOS は Seatbelt で、入れ子の sandbox（`rc=71`）では未適用です。Linux は Landlock で、ABI1（kernel 5.13）未満・無効化・seccomp による拒否では未適用です。
- **TUI：** `applied=false`（かつ mode が `off` 以外）の状態は、events のファイルの有無によらず、TUI の scrollback にも固定の文を 1 行出します。mode と backend だけを示し、`reason` は出しません。適用中は何も出しません。
- 依存キャッシュ（cargo・npm・pip・Playwright のブラウザ）はビルドとテストのために書き込み可能なままにします。workspace の外の汚染経路として残ります。

macOS の `mktemp` は `TMPDIR` を見ません。`mktemp -p "$TMPDIR"` か `$TMPDIR` 配下のテンプレートを使ってください。書き込みの適用の記録は `tests/corpus/apps/issue502-indirect-write/fixtures/macos-probe-results.md`、読み取りの適用の記録は `tests/corpus/apps/issue502-indirect-read/fixtures/macos-probe-results.md` にあります。

## Container workspace scope

`--workspace-scope container` は使い捨て container 用の opt-in スイッチです。
Bash・Read・Write・Edit の workspace のパス検査を緩めます。相対パスの起点は
`--cwd` のまま、`..` は正規化し、workspace の外の絶対パスを許します。資格情報
ファイル（home の秘密の場所、`.env` の 3 つの規則、`/run/secrets`、
`/var/run/secrets`）、`/proc/.../environ` などの `/proc` の環境・メモリ・fd・
cwd・root・maps・auxv のパス、CommandAgent の記録・状態（`.commandagent`、`.anvil`、state dir、
workspace の外の event/summary/trace/browser evidence、spill root、完了契約）、
破壊的なコマンド、`--allow`、`--offline`、profile ツールの隔離は残ります。
Read は symlink を実体に解決して
その path を検査し、Write と Edit は最後の要素の symlink を断ります。3 つとも
通常ファイル以外を断ります（Read は folder の中身を並べ、`.git/`・
`node_modules/`・`target/` を隠します）。

Read は、自分の session が保存した出力も開きます。開くのは、symlink を解決した
先がその session の `bash` か `kev` の folder の中にある、hard link が 1 本の
通常ファイルです。folder の中身は並べません。1 回の呼び出しで返すのは行の単位で
400 行までです。path と注記を含む結果の全体は 24,000 byte までです。指定した範囲の
行を省いた時は、次の `start_line` を結果に書きます。1 回の結果に入らない 1 行は
`sed` と `cut` を案内します。保存した出力への
Write と Edit は断ります。これを含め、断った記録の path と `/proc` の Read は
model に返し、run 全体の path の拒否の上限（5 回）に数えます。6 回目で run は
終わり、同じ拒否の繰り返しはそれより早く終わります。

run は `run_start` の追加 field（`workspace_scope`・
`workspace_scope_container_detected`）、画面・summary の 1 行、workspace の外の
`changed_paths` を記録します。併用できないものは `--sandbox required`・
`COMMANDAGENT_RUN_BUDGET`・state dir が workspace そのもの、その親 folder、または
`/` の時です。
`--sandbox off` は許し、字句検査だけになります。`--sandbox auto` では、
緩めた Bash のコマンドだけが workspace の書き込み制限を外れます。ほかの Bash の
コマンド、検証、依存関係のセットアップは制限を保ちます。macOS の Seatbelt は
読み取り拒否と、記録・状態・home の秘密・workspace の資格情報ファイルの書き込み拒否を保ち、run の一時
ディレクトリだけを最後に許し直します。Linux の Landlock は読み取りの権利と
ABI2 以上で `/` の `AccessFs::Refer` だけを扱います（ほかの書き込み権利は扱いません）。
ABI1 では folder をまたぐ移動と hard link は失敗し、読めない場所から読める場所への
移動は kernel が拒否します。この選択を付けると、`bash_sandbox_status` の `reason` には、
緩めたコマンドが書き込み制限を外れることと、kernel の限界も入ります。

`--workspace-scope container` では、最後まで読み取れたコマンドだけ Bash の制限を緩めます。読み取れるのは、`&&`・`||`・`;`・`|`・改行でつないだ単純なコマンド（`|` の先は、受け取ったものを文字や書庫として扱うプログラムだけ）、そのまま書いた語（引用符があってもよい）、行き先をそのまま書いた `cd`、そのまま書いたファイルへの出力のリダイレクト、読むだけの一部のコマンドに渡す `*`・`?`・`[..]` です。空白や、`|`・`;`・`&`・`$`・`(` などの文字を含む引用文は、表示する文、検索する文、文字として照合する文としてだけ読み取ります。緩める例: `make install`、`cp app /usr/local/bin/app`、`cd /tmp && mkdir b`。緩めない例: `cp "$f" /tmp/`、`bash -c 'make install'`。`su`・`ssh`・`watch`・`parallel` などのプログラムは、まったく読み取りません。最後まで読み取れないコマンドには、Bash のふつうの検査と OS の隔離がそのまま掛かり、この選択はさらに次の検査を足します。`/run/secrets` と `/var/run/secrets` の読み取りを断ること、`xargs` による削除・移動と、`xargs` が shell や変数で名前を決めたプログラムを動かすことを断ること、workspace の一番上のフォルダそのものの削除・移動・権限の変更を断ること、守る場所を指す語を断りうることです。結果に 1 行の注記が付くことがあります。`python3 -c`・`node -e`・`perl -e` に渡す文と `git commit -m` の文も、守る場所と照合します。表示するだけの、空白を含む引用文（`echo`・`printf`・`git commit -m` の文）では、`.env` のように `/` のない名前は照合しません。

| 形 | 読み取り |
|---|---|
| `'ab'`・`"ab"` | できる |
| `echo`・`printf`・`git commit -m`・`python3 -c`・`node -e`・`perl -e` に渡す、`grep` の検索する文にする、または `sed`・`awk`・`jq` のプログラムにする `'a b'`・`"a b"` | できる。ほかの場所ではできない |
| `sed` の文。アドレスと `g`・`p`・`i`・`I`・数字の印だけが付いた 1 つの `s/a/b/`、またはアドレス付きの `p`・`d`・`q`・`=` の並び（`1,20p;30p`） | できる。ほかの文はできない |
| `system`・`getline`・`ARGV`・`@`・1 つだけの `\|` か、名前が文字で始まらない `print >`（`print > $1`）を含む `awk` の文 | できない |
| `*`・`?`・`[`・`{a,b}` を含む path がある、`python3 -c`・`node -e`・`perl -e` の文 | できない |
| 守る場所の名前だけの語（`echo .env`） | 断る |
| `\` で終わり、次の行へ続く行 | できる |
| `echo`・`printf` に渡す `$?`・`"$?"` | できる。ほかの場所ではできない |
| ほかの `$`、バッククォート、`$'..'`、`$((..))` | できない |
| 中が読み取れ、`echo`・`printf` で表示する、引用符のない `$(..)` | できる。ほかの場所ではできない |
| `ls cat head tail wc file stat du grep` に渡す `*`・`?`・`[..]` | できる。ほかではできない |
| `> f`・`>> f`・`2> f`・`2>> f`・`2>/dev/null`・`2>&1`・`>&2` | できる |
| `&> f`、`< f`、heredoc、`( )`、`{ }`、`&`、ループ、関数、`A=b cmd` | できない |
| 文字や書庫を読むプログラム（`grep`・`sort`・`tee`・`tar` など）への `\| program` | できる |
| pipe の先のほかのプログラム | できない |
| `cp mv install tar unzip sed awk jq grep find make ninja git ls du sort wc xz gpg` のオプション。よく使うものを省略せずに書いた形（`-r`、`-xzf`、`-j4`、`--exclude=x`） | できる。ほかのオプションと、短く縮めた綴りはできない |
| ほかのプログラムのオプションの `--name=value` と `-F:`。`-I/path` | できる。`-I/path` はできない |
| `-j4`・`-la` のように、短いオプションにつなげた文字や値。その一部が守る場所の名前になる時（`/proc/1` での `-fenviron`） | できる。守る場所の名前になる時はできない |
| `..` を含むか、リンクを通るフォルダを渡す `-C`。短いオプションにつなげた値と一緒に使う `-C`（`-C sub -fx`） | できない |
| `env A=b cmd`。オプション付きの `env` | できる。オプション付きの `env` はできない |
| ほかのプログラムの、プログラムを動かすオプションや、ファイル名やオプションをほかから受け取るオプション（`rg --pre`、`rsync -e`、`curl --config`） | できない |
| script かプログラムの文を渡した `python3`・`node`・`perl`・`ruby`・`php`。どちらも渡さない形と `-` | できる。渡さない形と `-` はできない |
| `python3 -m` に `pip venv pytest unittest build json.tool http.server ensurepip compileall py_compile` を渡す形 | できる。ほかの module はできない |
| `sudo`・`doas`・`gosu`・`su-exec`・`strace`・`ltrace`（オプションがあってもなくても） | できない |
| workspace の script を呼ぶ `bash FILE [ARGS]`・`sh FILE [ARGS]`。前に `cd DIR &&` が 1 つあるものも（下を参照） | できる |
| 同じ呼び出しで、FILE の前に option があるもの（`bash -e x.sh`、`bash -c ..`）、前後に `;`・`&&`・`\|\|` があるもの、`./bash`・`/bin/bash`・`env bash`・`A=b bash`・`timeout 60 bash` | できない |
| ほかの場所にある shell、`chdir`、`eval`、`source`、`export`、`time`、`ln`、`xargs` | できない |
| `command -v name`。`command name` | できる。`command name` はできない |
| `su`・`ssh`・`watch`・`parallel` など。`docker exec`・`flock -c` に渡す引用文 | できない |
| 名前で探す `find`（名前どうしの `-o` や `-not -path` が付いてもよい） | できる |
| `-exec`・`-delete`・`-fprint`・`-fls` 付きの `find` | できない |

workspace の shell script は、次の 1 つの形で呼べます: `[cd DIR &&] bash|sh FILE [ARGS]`。`cd`・`bash`・`sh` はそのまま書き、`cd` は 1 つまでです。

- FILE は workspace の中にある通常の file で、保護する場所ではないものです。DIR は workspace の中の folder で、そこまでの道に link がないものです。どちらも `..` を含みません。
- DIR・FILE・引数は文字どおりの語です。空白や shell の記号を含む quote した語と、引数に書いた shell の名前（`bash gen.sh sh`）も緩和しません。後ろに続けられるのは、file への出力、`2>&1`、読むだけの program への pipe だけです。
- workspace の外へ出る link と、`.commandagent` の下の file は断ります。folder、FIFO、存在しない file は緩和しません。
- コマンドには、直接の呼び出し `./FILE` と同じ OS sandbox と環境変数を使い、`BASH_ENV` と `ENV` は渡しません。FILE に実行権は要りません。1 行目で program は選ばれません。
- `/` を含まない `bash gen.sh` は、これまで通常の閉じ込めで動いていましたが、緩和して動くようになります。
- FILE の中身は検査しません。

既知の限界: FILE と DIR はコマンドを始める前に調べます。その後の差し替えは `./FILE` と同じように見えません。前の呼び出しが残した process、container の別の process、そして同じ呼び出しの中では、file を書く pipe の program や FILE を指す出力の redirect が差し替えられます。これらは shell と同時に始まるためです。

緩めるコマンドに書かれたすべての語、リダイレクト先、`cd` の行き先を、守る場所（資格情報のファイル、`/run/secrets`、`/var/run/secrets`、`/proc` のプロセスの項目、CommandAgent の記録・状態）と照合します。プログラムが組み立てる path は見えません。workspace の外にある、守る場所の親フォルダは、名前を並べること、新しいファイルの置き場所にすること、`cd` で移ることだけができます。中まで読むこと、そこへの展開（`/tmp` を除く）、削除、移動、権限の変更は断ります。`find / -name pmars` のような名前での検索の結果には、守る場所の中の名前が出ることがあります。`ls /tmp/*` や `ls /*` のように、守る場所に一致しうる pattern は断ります。

`xargs` による削除・移動、`xargs` が動かす shell、`xargs` が変数から決めるプログラムは、この選択では断ります。`find` の後でも、コマンドの残りが読み取れない時でも、引用符の中の shell の文でも同じです。対象が文字から決められないためです。

文字の検査は事故を減らすもので、境界は使い捨ての container と OS サンドボックスです。守るのは上に挙げた場所だけで、`/usr` や `/etc` のような system のフォルダを消すことは断りません。

文字の検査には、次のものは見えません。

- プログラムが自分で開くファイルと、プログラムが組み立てたり pattern で選んだりする path（`python3 -c "open('/opt/' + 'data')"`）
- ファイルに書かれたプログラムの文（`awk -f x.awk`）。前のコマンドが書いたものも同じです（`echo '..' > run.sh && ./run.sh`）
- よく使う検索と書庫の道具のほかの、今いるフォルダを自分でたどるプログラム
- 写す時に一緒に入るもの。`cp -r . /opt/app` は `.env` と記録も写します

Linux では、緩めたコマンドについて、OS は次のものを守りません。

- 記録・状態。Bash から起動したプログラムは記録・状態ファイルを書き換えられます
- workspace の中の記録と `.env`
- ホームの資格情報への書き込みと削除
- 守るフォルダの中の名前。並べることはできますが、中身は読めません

`--sandbox off` の時や backend が使えない時は、文字の検査だけになります。

緩めなかったコマンドが path の検査で断られた時や、OS の隔離の下で失敗した時は、そのコマンド（または分けて動かした各部分）を緩めずに扱ったことを伝える短い 1 行が結果に出ることがあります。原因は書きません。そのまま書いた語だけの単純なコマンドは、緩められやすくなります。

`--workspace-scope container` の限界:

- この選択を付けても、壊すコマンドの検査はそのまま働きます。`rm -rf` のうち、`rm -rf /...` と `rm -rf ./...` の形は、コマンドが緩められていて、その文字列が素の `rm` 呼び出しである場合のほかは、断ったままです。素の呼び出しとは、`rm` がコマンドの最初の語で、引用の中やほかのプログラムに渡す文字列の中ではないものです。引用の外に backslash・丸かっこ・backtick・コメント・heredoc があるコマンドも断ったままです。この検査のほかの文字列は、今までどおり断ります。
- 内部エラー（panic）で終わった時の summary には、この行は出ません。その時は `events.jsonl` の `run_start` で分かります。
- この選択を使う時は、provider の鍵を含む CommandAgent の process の環境変数を、Bash から起動した command が読めるものとして扱ってください。文字の検査は、見える `/proc/<pid>/environ` を断りますが、program が自分で開く場合や、`ps eww`・`ps auxe` のように path を書かないコマンドは止められません。取り消せる鍵を使い、使い捨て container の中だけで使ってください。
- Linux では、同じコマンドの中で、読み取り許可の展開が再帰した folder（`$HOME` など）の直下に
  作った file は、そのコマンドの中では読めません（次のコマンドでは読めます）。
  `/tmp` と workspace・キャッシュの直下に作った file は同じコマンドで読めます。
- 資格情報や記録の inode を無害な名前で指す hard link、検証コマンド
  （`/usr/local/bin/...`）や共有ライブラリを置き換えて検証を偽ることは、書き込める
  container では完全には防げません。
- Bash では、リダイレクト先か引数として `/dev/stdin`・`/dev/stdout`・`/dev/stderr` の
  3 つだけを許します。Read・Write・Edit は `/dev/std*` と `/dev/fd` を断ります。
- proxy・package-index の変数: 子コマンド（Bash・検証・依存関係のセットアップ・
  ブラウザの検査）へ、`http_proxy`・`https_proxy`・`no_proxy` と、その大文字の名前、
  `PIP_` か `UV_` で始まる名前を、CommandAgent の process の値のまま渡します。
  `ALL_PROXY`、provider の鍵、`--api-key-env` で指定した変数、そのほかの名前は渡しません。
  profile ツールと artifact-contract の adapter には、どれも渡しません。
  `--offline` の時は、proxy の 6 つの名前と、`PROXY` を含む `PIP_`・`UV_` の名前を渡しません。
- これらの変数の中の password と token は、出力と記録の中で伏せます。URL に書いたままの形、
  `%xx` を戻した形、`user:password` の base64 の形が対象です。次のものは伏せません。
  8 文字より短い password か token（run の最初に警告を出します）、ふつうの password と
  並ぶユーザー名、URL の path か query の中の token、`*_USERNAME` の変数の中の token、
  コマンドが自分でファイルに書いた中身です。
- 変数を渡さないという警告が出た時は、URL の中のユーザー名と password の特別な文字を
  `%xx` で書き、8 文字以上で、ふつうの単語ではない password を使ってください。
- `no_proxy` に `localhost,127.0.0.1` を入れてください。手元の server の検査にも proxy の
  変数が見えるためです。`apt` が読むのは小文字の名前だけです。

## 対話型 REPL の操作

1 回の TUI セッション内で、`/model <id>` と `/provider <name>` は executor の
選択を変更し、`/profile <name>` は明示 profile を変更します。これらの設定は新しい
Gate 1 カードに適用され、`/status` に表示されます。すでに表示済みのカードは固定済みの
identity を維持します。実行時の使用法と例は、グループ化された `/help` または
`/help <command>` で確認できます。`/status` は現在の実行を残りのセッション設定より
先に表示し、`/last` は直近の結果を再表示し、`/clear` は端末画面を消去します。

`/confirm` は、最新の確認待ち Gate 1 カードに表示された完全な hash を常に受け付けます。
対話プロンプトでは、概要カードの `[y]` キー（`y`）でも同じ確認待ちカードを確認でき、
`n` や `/cancel` はカードを破棄します。既定では `/confirm sha256:77cd5e23` のように、
8 桁以上の 16 進数を持つ canonical な `sha256:` 前方一致も受け付けます。
CommandAgent の起動前に `COMMANDAGENT_STRICT_CONFIRM=1` を設定すると完全 hash を
必須にできます。前方一致は、confirmation を保存する前に固定済みの完全 hash へ展開
されます。Gate 1 カードを確認すると、GUI と同じツール許可範囲
（`read,write,bash:verify`。より狭い `--allow` とは交差）がその確認済み実行に限り
付与されます。カードに表示される自動復旧の試行は、同じ確認と同じ許可範囲の中で実行
されます。次の実行と `/directive` の継続はそれぞれの確認に従います。その他の
コマンドは引き続き拒否され、`--yes` はすべてを許可し、ヘッドレス実行は `--yes` も
`--allow` も無ければ従来どおり拒否します。GUI と一致するのは許可範囲だけです: GUI は
OS サンドボックスを必須にしますが、REPL の既定 `--sandbox auto` はサンドボックスの
backend が使えないとき字句検査だけで続けます。検証コマンドはこの workspace 内の
コードを実行します。許可された範囲外のツールが拒否されたときは、次の一手が
`elevated_model` ではなく `approval_required` になります。

同じ REPL セッションで run が終わったあとの新しいプレーンテキストの依頼は、それ自体の確認が必要な
新しい Gate 1 カードになります。前のカードの確認や confirmed-run のツールスコープは引き継がれ
ません。新しいカードを `n` でキャンセルすると終了した run の操作へ戻ります（終了した run が
なければ Collecting）。現在の stream に `route_confirmed` がある場合、次の依頼は既定の
`.commandagent/runs/<new id>/events.jsonl` に回転し（`UnmeasuredComplete` のあとも、
`COMMANDAGENT_EVAL_EVENTS` 設定時も含む）、確認前に新しいパスの 1 行通知を表示します。run の
直後の `y` / `n` は通常の依頼です。`/pack` の run が stream を共有する点は既知の制限です。
回転・保護された run の summary の変更ファイルは runner が記録したパスのみで、記録がなければ
`not recorded`（未記録）となり、run/evidence ディレクトリは含みません。終了済み run を
`COMMANDAGENT_EVAL_EVENTS` で開き直す既存の起動時 `run_start`・summary 書き換えは制限として残り、
セッション終了時に開いたままの区間を閉じます。

`/provider` が切り替えられるのは組み込みの 5 名 `ollama`、`lm-studio`、`openai`、`gemini`、`anthropic`
だけです。汎用 `openai-compatible` は base URL やキー変数を含めて起動前に
`--provider`、`--base-url`、`--api-key-env`、または preset で設定します。変更する場合は
`/provider` ではなく設定を見直して CommandAgent を再起動してください。executor プロバイダが
OpenAI のとき、`/model <id>` と `/provider openai` への切替は、起動時と同じ検査で曖昧な
alias `gpt-5.6` を拒否します。

REPL 履歴は `--state-dir` 配下の
`workspace-history/<canonical-workspaceのsha256>.txt` に分離されます。アクティブな
workspace のファイルだけを読み込み、履歴ヒントは 2 文字以上の入力後に 1 行へ収まる長さで
表示します。以前の共有 `<state-dir>/history.txt` は読み込み、移行、変更、削除を行わないため、
既存履歴を保持しながら別 workspace で露出させません。

## 既定値と優先順位

Clap の既定値として宣言された値だけが、設定解決より前に固定されます。model、provider、
context budget、timeout、profile、footer、stream などは `Config::from_cli` で実効既定値が
決まります。フィールドごとの正確な層は[設定](configuration.md)を参照してください。

### 重要な解決後の既定値

| 設定 | 実効既定値 |
| --- | --- |
| `num_predict` | `8192` |
| `max_iterations` | `12` |
| `chat_timeout_secs` | いずれかのプロバイダ役割が Ollama または LM Studio なら `600` 秒、両方がリモートなら `180` 秒 |
| `chat_retries` | 最初の試行後に `1` 回再試行 |
| `context_budget` | `65536` |
| `ollama_host` | `http://localhost:11434` |

### stream の手番の期限

stream の手番（`--stream on` の SSE 経路と、transport が stream するすべての scope）
は、idle（chunk の間）の期限と、それとは別の全体の上限で制限されます。どちらも
既定では未設定なので、どちらも設定しないとき stream の手番も非 stream の手番も今までと
同じに振る舞います。

- `--stream-idle-timeout-secs <SECS>`（preset `stream_idle_timeout_secs`）：この秒数の
  間 SSE chunk が届かなければ手番を中止します。token を出し続ける stream はこれに
  達しません。
- `--stream-total-timeout-secs <SECS>`（preset `stream_total_timeout_secs`）：stream の
  手番の全体の上限。未設定のとき、idle の期限が設定されていても全体の上限は
  `chat_timeout_secs` のままです。

優先順位は `chat_timeout_secs` と同じです（CLI > preset）。#1142 と #1156 に従い、
最初の chunk の後の期限は `… after partial output` の終端の打ち切りであり、送り直しません。
どちらの期限が効いたかは、既存の `timeout_source` に `stream_idle` または `stream_total`
として記録します。これらの期限は stream の手番だけを制限し、非 stream の手番は
`chat_timeout_secs` の単一の上限のままです。`--doctor` は効いている idle の期限と
全体の上限を、その出どころとともに表示します。

### Cold-start 待機

`cold_start_timeout_secs` は preset 専用の設定です（CLI flag はありません）。
`openai-compatible` / CommandInfer endpoint で cold start を待つ上限秒数（正の整数）です。
既定では無効で、宣言された CommandInfer では 120 秒で自動有効になります。
`--chat-retries 0` はプロバイダの再試行と cold-start 待機の両方を無効にします。
詳細は[プロバイダ](providers.md#オンデマンド-backend-の-cold-start-待機)を参照してください。

### 組み込みの既定モデルが無いとき

`--model` も preset の `model` も指定しない場合、組み込みの既定モデルが使われます。
そのモデルが Ollama ホストに無いとき、provider エラーや `--doctor` はそれを報告し、
自分で選んでいないタグの pull を求める代わりに、`ollama list`、
`commandagent --provider ollama --model "<id>"`、`.commandagent/config.toml` の
preset の `model` を案内します。詳細は
[設定](configuration.md#組み込みの既定モデルが無いとき)を参照してください。

### 排他関係と組み合わせ

- `--footer` と `--no-footer` は Clap レベルで排他であり、同時に使えません。
- `--preset` と `--no-preset` は Clap レベルで排他です。`--preset` を省略したときは、
  探索した設定ファイルのトップレベル `default_preset` が preset を選びます。`--no-preset` は
  この呼び出しでそれを無効にします。preset の pack と矛盾する明示 `--pack` や、CLI の
  上書きで生じた役割の衝突では、エラーが `--no-preset` を案内します。
- `--allow` は `read`、`write`、`bash:verify` を反復またはカンマ区切りで受け付けます。
  指定した場合、省略したツールクラスは拒否されます。`--yes` は後方互換の全ツール許可です。
  確認した REPL の Gate 1 カードは `read,write,bash:verify` をその実行に限り付与し、
  明示 `--allow` とは交差します（広げません）。
- CommandAgent 自身の workspace 変更も同じ `--allow` の範囲に従います。`write` が無いと、
  scaffold、manifest/config の修復、entrypoint の chmod、依存関係セットアップと
  manifest 書き込み、hook の復元、compile rollback、Recovery の source 同期を拒否し、
  パスと trigger ごとに 1 回 `host_write_suppressed` イベントを記録します。必要なファイルは
  欠けたままか無効のままなので、実行は正直に non-full で終わります。必要なファイルと
  依存関係が既に揃っている workspace は `full` に到達できます。
  `.commandagent/`・`.anvil/`・state ディレクトリは書き込み可能なままで、検証コマンドや
  probe が残すファイルは対象外です。`--allow` も `--yes` も無いヘッドレス実行は従来どおり
  host 書き込みを許可します（既知の制限）。
- `--yes` と `--allow` は、workspace の資格情報ファイル（`.env`、`.envrc`、`.npmrc`、
  `.pypirc`、`.netrc`、`.git-credentials`、`.ssh` 配下、`.aws/credentials`、
  `.docker/config.json`、`.config/gcloud/application_default_credentials.json`、
  `service-account*.json`、`*.private.key`、`*.private.pem`、`*.p12`、`*.pfx` など）に
  対する Read/Glob/Grep/Write/Edit の遮断と、Bash/argv の明示した直接参照の実行前拒否を
  解除しません。例外は `.env.example`、`.env.sample`、`.env.template` の厳密な basename
  だけで、`.env.example.local` のような変種は拒否され、template 名から秘密への symlink も
  拒否されます。親ディレクトリの symlink（`keys` → `.ssh`、`cfg` → `.aws` など）経由や、
  canonical target がワークスペース外になる path も Read/Write/Edit/Grep で拒否され、
  広域列挙では秘密本文を出さずにポリシー除外を知らせます。詳細は
  [セキュリティモデル](../../../SECURITY.md) を参照してください。
- Clap は構文解析中に一部の組み合わせを拒否します。`--workflow` は `--intent` と排他で、
  `--origin` には `--workflow` が必要です。`--doctor`／`--extensions`／`--runs`／`--operator-check` の
  JSON グループと pack 直接アクショングループは、それぞれ 1 つだけ受け付けます。例えば
  `--doctor --runs` は Clap レベルの排他です。
- 構文解析後、解決済み設定はアクション選択フラグを 1 つだけ受け付け、違反すると
  `only one action selector can be used at a time` で失敗します。例えば `--prompt x --ux-demo`
  は、どちらも単独では有効な selector のため、この検査に到達します。`--origin` なしの
  `--workflow` もここで `--workflow requires --origin` として失敗します。
- `--completions` と `--generate-man` は、他のすべてのアクション選択フラグおよび
  末尾のゴールと Clap レベルで排他です。併用した呼び出しは生成を始める前に拒否されます。
- 実行前の引数・設定の拒否は、run の開始前に exit `2` で終了し、run summary を
  生成しません。詳細は [headless 実行](../../user/headless.md)を参照してください。
  `--doctor` は例外で、診断経路を通り、失敗した Configuration 検査を report（JSON を含む）に
  記録して exit `1` になります。例えば `--ux-demo --doctor --json` は、通常の exit `2` ではなく
  JSON report とともに exit `1` になります。
- `--packs`、`--pack-verify`、`--pack-pin` は Clap レベルの直接アクションです。
  相互、run アクション、`--pack`、`--pack-hash` と排他です。一覧では
  `--extension-root` を使えますが、verify と pin は対象 directory を直接取ります。
- `--extensions` は read-only で `--extension-root` を受け付けます。省略時は
  トップレベルの `extension_root` 設定を解決します。`--json` は `--doctor`、
  `--extensions`、`--runs`、`--operator-check` に適用され、これらの対象なしで使うと拒否されます。
- `--operator-check` は run と同じように設定を解決し、非対話の `--prompt` run として判定します。
  provider は呼ばず、何も残しません。すべての検査が通れば exit `0`、1 つでも通らないか確かめ
  きれなければ `1`、設定そのものが拒否されれば run と同じく `2` です。ほかのすべての action、
  末尾のゴール、`--summary-json` と排他です。
- `--plan-steps`、`--plan-run`、`--ultra-plan`、`--ultra-plan-run` には末尾のゴールが必要です。
- `--validate-plan` は offline かつ read-only の action で、実行 action および生成物 action の
  すべてと排他です。step plan、UltraPlan、recovery UltraPlan YAML を受け付けます。詳細は
  [Plan YAML の編集](plan-yaml.md)を参照してください。
- `--planner-provider` が実行プロバイダと異なる場合、明示または preset の
  `planner_model` が必要です。なければ起動に失敗します。
- 汎用プロバイダに解決される役割には base URL が必要です。executor、planner、classifier の
  いずれかが `openai-compatible` の場合は `--base-url` または preset の `base_url` を指定します。
  preset で classifier だけを汎用プロバイダにする場合も含みます。汎用プロバイダの役割がない
  状態で `--base-url` や `--api-key-env` を指定すると、解決済み設定が拒否します。これらは
  Clap の `requires` ではありません。
- `--think` には、解決後の provider 役割の少なくとも一方で Ollama が必要です。
  両方が別プロバイダの場合、フラグを無視せず起動に失敗します。
- 直接 minimal-loop prompt では `--fresh-session` が `--resume` より優先されます。
  これらのセッションスイッチはスラッシュコマンドによる plan 再開には使われません。
- `--init-profile` には既存の `--extension-root` が必要です。短い draft v2 manifest を作成し、
  既存ファイルは上書きしません。
- `--validate-manifest` は profile を登録・実行せず、v1/v2 profile manifest または v1 overlay を
  検証します。失敗時はファイル、行、列、理由を 1 回だけ表示します。

## 設定雛形

`--init-config` はアクティブな workspace（現在の directory、または `--cwd`）に
`.commandagent/config.toml` を作成します。prompt を送らずにローカルの Ollama / LM Studio
endpoint を probe します（`--ollama-host` と `--lm-studio-host` で host を選び、`--offline`
では loopback 以外の endpoint を見ません）。ローカルモデルが見つかると、検出した provider と
model を持つ active な `default_preset = "default"` と `[preset.default]` を書き込むため、
フラグなしで CommandAgent を動かせます。モデルが見つからない場合は、`default_preset` と
`[preset.default]`（`model = "<your-model>"`）をコメントアウトして書き、コメントを外すか
`commandagent --init` を実行するよう案内します。既存の config は変更しません。

```bash
commandagent --init-config
commandagent --init
```

## シェル補完と man ページ

どちらの機能も現在の Clap コマンド定義から生成するため、新しいフラグは自動的に反映されます。
補完登録は各補完要求をインストール済み binary へ委譲します。`--model` と
`--planner-model` では、既定の Ollama `/api/tags` と LM Studio `/v1/models` を短時間だけ問い合わせ、
model ID を統合します。どちらかが到達不能でも警告は出しません。生成物の出力先は stdout だけです。
ユーザー所有の導入先へリダイレクトし、CommandAgent の更新後には再生成してください。

`scripts/setup.sh` は検出した Bash、Zsh、Fish 用の補完を導入するか確認します。
手動で導入する場合は、利用するシェルに対応するコマンドを実行します。

Bash の標準的なユーザー別 `bash-completion` ディレクトリ:

```bash
completion_dir="${BASH_COMPLETION_USER_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/bash-completion}/completions"
mkdir -p "$completion_dir"
commandagent --completions bash > "$completion_dir/commandagent"
```

Zsh では `_commandagent` 関数を `fpath` 上のディレクトリへ置き、補完を初期化します。

```zsh
completion_dir="${XDG_DATA_HOME:-$HOME/.local/share}/zsh/site-functions"
mkdir -p "$completion_dir"
commandagent --completions zsh > "$completion_dir/_commandagent"
fpath=("$completion_dir" $fpath)
autoload -Uz compinit && compinit
```

最後の 2 行は `.zshrc` に保存してください。Fish の場合:

```fish
set completion_dir (string join / (set -q XDG_CONFIG_HOME; and echo $XDG_CONFIG_HOME; or echo $HOME/.config) fish completions)
mkdir -p $completion_dir
commandagent --completions fish > $completion_dir/commandagent.fish
```

Fish はこのパスを自動的に読み込みます。PowerShell では生成したスクリプトを保存し、
現在のセッションまたは `$PROFILE` からドットソースします。

```powershell
commandagent --completions powershell > "$HOME/.commandagent-completion.ps1"
. "$HOME/.commandagent-completion.ps1"
```

Elvish も `commandagent --completions elvish` で生成できます。出力は利用中の
Elvish 設定に合わせて読み込むか保存してください。

生成した man ページを一般的なユーザー別パスへ導入する場合:

```bash
man_dir="${XDG_DATA_HOME:-$HOME/.local/share}/man/man1"
mkdir -p "$man_dir"
commandagent --generate-man > "$man_dir/commandagent.1"
man -l "$man_dir/commandagent.1"
```

明示パスなしの `man commandagent` で検索させるには、親の `man` ディレクトリを
`MANPATH` に追加してください。

## 例

```bash
# 既定値で対話型 TUI を起動する。
commandagent

# クラウドプロバイダで実行 prompt を 1 件処理する。
commandagent --provider gemini --model gemini-model-id \
  --prompt "現在のワークスペースを説明してください"

# 役割と profile を明示して UltraPlan を生成・実行する。
commandagent --provider ollama --model local-executor \
  --planner-provider openai --planner-model openai-model-id \
  --profile nextjs --ultra-plan-run 3011ポートでNext.jsアプリを作成してください

# 端末で固定フッターの描画が乱れる場合に無効化する。
commandagent --footer off
```
