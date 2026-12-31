# 設定

[English](../en/configuration.md) | [ガイド目次](../README.md)

CommandAgent は `--cwd`、またはプロセスの現在のディレクトリからアクティブなワークスペースを
正規化した後に設定を解決します。設定ファイルを読み込みますが、ファイルや preset を自動作成・
自動追加することはありません。

## 解決の優先順位

すべての層をサポートするフィールドの順序は次のとおりです。

```text
CLI フラグ > 選択した preset のフィールド > トップレベル設定キー > 組み込み既定値
```

解決はフィールド単位で行われ、すべての設定が 4 層すべてをサポートするわけではありません。

| フィールド | 実装されている順序 |
| --- | --- |
| `prompt_layout`、`plan_preset` | CLI > preset > トップレベルキー > 計算値／組み込み既定値 |
| `lang` | CLI `--lang` > トップレベルキー > `LC_ALL`／`LC_MESSAGES`／`LANG`（`ja*` -> `ja`、それ以外は `en`） |
| `narration` | `--quiet` > preset > トップレベルキー > `normal` |
| `footer` | `--no-footer` または `--footer` > preset > トップレベルキー > `on` |
| `stream` | `--stream` > preset > トップレベルキー > REPL ではオン、直接アクションではオフ |
| `model`、`provider`、`context_budget`、`chat_timeout_secs`、`num_predict` | CLI > preset > 組み込み／プロバイダ依存の既定値 |
| `cold_start_timeout_secs` | preset 専用。既定は無効、宣言された CommandInfer は `120` で自動有効、`--chat-retries 0` で無効 |
| `step_wall_clock_cap_secs` | `--step-wall-clock-cap-secs` > `COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS` > preset > `900` 秒 |
| `bash_timeout_secs` | `--bash-timeout-secs` > `COMMANDAGENT_BASH_TIMEOUT_SECS` > preset > `180` 秒 |
| `base_url`、`api_key_env` | CLI > preset。`openai-compatible` のみが使用し、base URL は必須 |
| `ollama_host` | `--ollama-host` > preset > `http://localhost:11434`。`ollama` の役割でのみ使用 |
| `api` | `--api` > preset > `chat_completions`（OpenAI と LM Studio） |
| `tool_protocol` | CLI > preset > プロバイダ能力の既定値 |
| `planner_model`、`planner_provider` | CLI > preset > 実行役割から継承。異なるプロバイダには planner model が必要 |
| `planner_think` | 明示した `--think` > preset > `false`。CLI flag は executor の上書きとしても維持 |
| `classifier_model`、`classifier_provider` | preset > planner 役割から継承。異なるプロバイダには classifier model が必要 |
| `profile` | CLI > preset > ゴール／ワークスペース推論 > `generic` |
| `pack` | CLI `--pack` > 選択 preset。明示値が矛盾すると失敗 |
| `extension_root` | CLI `--extension-root` > トップレベルキー > repository のみ探索 |
| `default_preset` | `--no-preset` > `--preset` > 設定ファイル探索パスで最初に見つかったトップレベル `default_preset` > なし |
| `think`、`lm_studio_host`、`max_iterations`、`chat_retries`、`style`、`state_dir`、その他の CLI 専用フィールド | CLI 値または CLI 宣言／組み込み既定値。設定ファイルでは受け付けない |

timeout の既定値は、executor、planner、classifier のいずれかが Ollama または LM Studio なら `600` 秒、
全役割がリモートなら `180` 秒です。
`context_budget` の既定値は `65536` です。`num_predict` の既定値は `8192` で、思考と
ツール呼び出しの引数が 1 つの出力予算を共有する思考ありモデル向けに preset で引き上げられます。
`plan_preset` は通常 `none` ですが、明示した `data` と
`fix` または `investigate` の組み合わせでは、planner model の既定値を適用する前に `profile` を
計算値として選ぶことがあります。

`context_budget` は、次ターンでプロバイダが報告する入力トークン数（prompt トークン数）を測る値です。
可視履歴の文字数だけではありません。プロバイダが `context_budget` 以上の値を報告すると、
minimal loop は次の要求の前に圧縮します。まず古い推論ブロックをまとめて消し、
それでも射影トークン数が `context_budget` 以上なら、古い呼び出しと出力の組だけを、
低い水位（固定オーバーヘッド（ツールのスキーマとシステムプロンプト）と予算の中点と
予算の 75% の大きい方）まで削除します。トークンの条件では、先頭のシステムプロンプト、
最新の user メッセージ、直近の呼び出しと出力の組は削除しません。保護された証拠は
文字数の条件と同じ集合です。新しいものから、`Read` のツール出力、エラーや回復可能な
アンカーに触れる `Edit` の出力、失敗・タイムアウト・中断・エラーを報告する `Bash` の
出力が対象です。トークンの条件は、削除すれば射影トークン数を `context_budget` 未満に
できる場合だけ保護された証拠を削除し、できない場合は残して超過を `over_budget` として
報告します。従来の文字数の条件（可視テキストの `context_budget * 4`）は 2 つ目の
トリガーとして残るため、値を報告しない、または過少に報告するプロバイダでも従来より
遅く圧縮されることはありません。文字数の超過のときは従来どおり保護された履歴を削除する
ことがあり、削除できない超過は従来と同じ警告を出します。固定オーバーヘッドだけで予算に
達する場合は従来の挙動のままです。prompt トークン数を
報告しない、または 0 を報告した応答は anchor を捨てるため、次のターンは古い値ではなく
推定値に戻ります。トークンのトリガーで動く圧縮は 1 件の `compaction_applied` イベントを
記録し、`trigger_basis`（`actual_usage`、`fallback_estimate`、`character_budget`）と
ホストが測った数値を載せます。`compaction_over_budget` の意味とキーは変わりません。

## 設定ファイルの探索パス

アクティブなワークスペースは、正規化した `--cwd` のパス、または `--cwd` がなければ正規化した
プロセスの現在のディレクトリです。TOML 形式のファイルは、優先度の高い順に次のとおり探索します。

1. `<workspace>/.commandagent/config.toml`
2. `<workspace>/.anvil/config.toml`
3. `$HOME/.commandagent/config.toml`
4. `$HOME/.anvil/config.toml`

トップレベルキーでは、そのキーを含む最初のファイルが優先されます。選択した preset では、
フィールドごとに最初の値が優先され、不足フィールドを後続ファイルから補えます。これにより、
[完全性の罠](#preset-の完全性の罠)に該当しない限り、ワークスペースの preset でユーザー preset の
一部だけを上書きできます。

`.anvil/` の設定名は legacy read として引き続きサポートされます。新しい run、plan、repair、
evidence は対応する `.commandagent/` subdirectory に書き込み、run inventory、resume 探索、
evidence consumer は適用可能な `.anvil/` read を維持します。既定の session と workspace history は
platform の `commandagent` state directory に書き込み、既存 state の load または copy-forward 時は
`anvilminimal` へ fallback します。

## Preset

`--preset <name>` で preset を選択します。`--preset` を省略したときは、トップレベルの
`default_preset` が preset を選びます。preset セクションでは、現在の 30 キーすべてを
受け付けます。文字列／列挙値はダブルクォートで囲み、数値はクォートなしの整数で指定します。

| Preset キー | 受け付ける値 | どの層にもない場合の実効 fallback |
| --- | --- | --- |
| `extends` | 親 preset 名 1 個 | 親なし |
| `pack` | exact な `"id@MAJOR.MINOR.PATCH"` selector | pack なし |
| `model` | model ID 文字列 | `qwen3.6:27b-coding-nvfp4` |
| `provider` | `"ollama"`、`"lm-studio"`、`"openai"`、`"openai-compatible"`、`"gemini"`、`"anthropic"` | `"ollama"` |
| `base_url` | credential、query、fragment を含まない HTTP(S) URL | `openai-compatible` では必須 |
| `ollama_host` | credential、query、fragment を含まない HTTP(S) URL。`ollama` の役割が無いときは無視 | `http://localhost:11434` |
| `api_key_env` | プロセス環境変数名 | bearer 認証なし |
| `api` | `"chat_completions"` または `"responses"` | `"chat_completions"` |
| `tool_protocol` | `"native"` または `"text"` | プロバイダ能力の既定値 |
| `planner_model` | model ID 文字列 | プロバイダが同じなら実行モデル。それ以外は必須 |
| `planner_provider` | `"ollama"`、`"lm-studio"`、`"openai"`、`"openai-compatible"`、`"gemini"`、`"anthropic"` | 実行プロバイダ |
| `planner_think` | `"true"`、`"false"`、`"low"`、`"medium"`、`"high"` | `"false"` |
| `classifier_model` | model ID 文字列 | プロバイダが同じなら planner model。それ以外は必須 |
| `classifier_provider` | `"ollama"`、`"lm-studio"`、`"openai"`、`"openai-compatible"`、`"gemini"`、`"anthropic"` | planner provider |
| `context_budget` | 非負のプラットフォームサイズ整数 | `65536` |
| `chat_timeout_secs` | 非負の 64 bit 整数 | プロバイダ依存の `600` または `180` |
| `cold_start_timeout_secs` | 正の 64 bit 整数。オンデマンドの `openai-compatible` / CommandInfer endpoint で cold start を待つ上限秒数。CLI flag は無し。`--chat-retries 0` で cold-start 待機も無効 | 未設定：無効（宣言された CommandInfer は `120`） |
| `step_wall_clock_cap_secs` | 非負の 64 bit 整数。structured stage ごとに適用 | `900`（15 分）。structured stage の無い run は step 全体で 1 つの上限 |
| `bash_timeout_secs` | 正の 64 bit 整数。model の Bash command 1 回の時間上限（秒）。0・負数・整数でない値は設定エラー | `180` |
| `num_predict` | 正の整数（`${ENV}` 展開可）。0・負数・整数でない値は構成エラー | `8192` |
| `profile` | profile 文字列 | 推論後に `"generic"` |
| `narration` | `"normal"` または `"quiet"` | `"normal"` |
| `footer` | `"on"` または `"off"` | `"on"` |
| `stream` | `"on"` または `"off"` | REPL ではオン、それ以外はオフ |
| `stream_idle_timeout_secs` | 正の 64 bit 整数。stream の手番で、この秒数の間 SSE chunk が届かなければ中止する | 未設定：全体の上限のみ |
| `stream_total_timeout_secs` | 正の 64 bit 整数。stream の手番の全体の上限 | 未設定：`chat_timeout_secs` が全体の上限 |
| `prompt_layout` | `"stable"` または `"legacy"` | トップレベル値、その後 `"legacy"` |
| `plan_preset` | `"none"` または `"profile"` | トップレベル／計算された planner 値 |
| `openrouter_provider` | `only`・`order`（provider slug の配列）と `allow_fallbacks`（boolean）だけを持つ 1 行の inline table。`openai-compatible` の役割が `provider` object として送る。例：`api = "chat_completions"` と `{ only = ["open-inference/fp4"], allow_fallbacks = false }`。`{}` は継承した table を解除（[プロバイダ](providers.md) を参照） | routing なし |
| `classifier_disable_thinking` | `true` または `false`。`true` のとき、generic `openai-compatible` の Classifier 役割が Chat Completions の本文に `"chat_template_kwargs": {"enable_thinking": false}` を付け、`reasoning_effort` を送らない。思考ありモデルが 64 トークンの classifier 上限内で答えられる。少なくとも 1 つの `openai-compatible` 役割を要求し、`Executor`／`Planner`、LM Studio、OpenAI、Ollama、Gemini、Responses API には送らない | `false` |
| `compatible_reasoning_replay` | `true` または `false`。`true` のとき、generic `openai-compatible` の役割が provider 自身の reasoning ブロックを後のリクエストで再送する（非ストリーミングと `stream = "on"` の SSE の両方）。少なくとも 1 つの `openai-compatible` 役割を要求する。空でない `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY` はこの値より優先される | `false` |
| `verify_commands` | 引用符付きの 1 コマンド、または引用符付きコマンドの配列。合格は指定コマンドが最終ツリーで通ったことだけを示し、そのコマンドの強さを保証しない。この版では合格しても `reduced`（または `static`）で、`full` にはならない | 宣言なし |

`extends` は単一継承です。子が定義したフィールドを優先し、不足フィールドを親から継承します。
親も 1 個の親を継承できますが、親が見つからない場合や `a -> b -> a` のような循環はエラーです。
継承したフィールドの診断 source は `preset:<parent>` のままです。

クォートした値には `${ENV_NAME}` 参照を 1 個以上含められます。CommandAgent はフィールド検証前に
process environment から展開します。文字列／列挙フィールドに加え、
`context_budget = "${COMMANDAGENT_CONTEXT_BUDGET}"` のようなクォートした数値にも使えます。
未設定、非 Unicode、または不正な変数参照は設定解決エラーとなり、`--doctor` では `✗` と表示します。
変数の値は表示しません。

**秘密情報の登録と伏せ字。** run は 1 個の SecretCatalog（秘密値の集合）を持ち、記録・表示・
provider 送信の各境界で同じ exact-value scrub を適用します。`sk-` や `AIza` などの形式による
推定 scrub も併用しますが、形式に合わない資格情報はこの値集合で保護します。登録元は次の範囲に
限り、process 全体の環境変数や任意の credential ファイルを再帰的に走査することはありません。

- provider key: 選択した role に関係なく、非空の `OPENAI_API_KEY`、`GEMINI_API_KEY`、
  `ANTHROPIC_API_KEY`、`LM_STUDIO_API_TOKEN`、および `openai-compatible` の `api_key_env`。
- workspace root 直下の `.env` と non-template の `.env.*`（`.env.example` 系は対象外）。
  収集は 64 ファイル・各 1 MiB・catalog 1024 値が上限です。読取失敗、上限超過、symlink の
  dotenv source は秘密を黙って捨てず、**設定解決を honest に拒否**します。
- preset の `${ENV}` 展開値。展開は validation 前に登録するため、後続の検証が失敗してもその値は
  error chain に現れません。`${ENV}` 展開値が URL として不正な場合、エラーは field と検証種別
  のみを示し、展開値は stderr・error chain・`--doctor` のいずれにも表示しません。

値の登録規則は次のとおりです。**8 文字未満**の資格情報の値（資格情報名 `TOKEN`、`API_KEY`、
`PASSWORD`、`PASSWD`、`SECRET`、`CREDENTIAL`、`PRIVATE` などを持つ値と provider／`${ENV}` の
値）、**marker 候補と一致する**資格情報の値、および**合算で 1024 値を超える**登録は、
**登録せずに起動時に honest に拒否**します（値は表示しません）。資格情報名でない一般の dotenv 値は
8 文字以上を保守的に登録し、`PORT=3000`、`true`、`dev` のような短い普通の値は秘密にしません。
登録済みの値はすべて**完全一致の置換**で扱い、自由入力 field を丸ごと伏せる処理は持ちません。
event 名・schema・status・verdict・type などの固定識別子と tool 名は、登録値と衝突しても
書き換えません。

伏せ字は session/events/UI feed/spool/failsafe/evidence/trace/summary、provider に送る会話コピー
と tool schema、表示用 stream callback に及び、切り詰め・escape・chunk 分割の前に完全値へ適用
します。認証ヘッダー、運用 Config、実行引数、検証元の観測値は元の値を保ち、event 名・schema・
key・type・順序・verdict・source_refs は変えずに値だけを置換します。置換 marker は登録値と衝突
しないものを選び（最終候補まで検査）、再適用は冪等です。秘密を含む動的 key は、要素数を保ち
無関係な key を変えずに安全な key へ投影し、投影できない場合は共有 API が honest に拒否できます。
登録していない秘密は形式推定で捕捉できる範囲に限られ、format 外・未登録の値は保護されません。
過去の記録は表示時に保護し、書き戻しません。

```toml
[preset.team_base]
provider = "openai-compatible"
base_url = "${TEAM_LLM_URL}"
model = "${TEAM_EXECUTOR_MODEL}"
planner_model = "${TEAM_PLANNER_MODEL}"

[preset.alice]
extends = "team_base"
model = "${ALICE_EXECUTOR_MODEL}"
```

次の complete preset は、現在のローカル実測で推奨できる役割分割を示します。built-in default では
ありません。利用前に
[役割別の実測根拠と適用範囲](../model-probe-results/2026-08-22-local-role-pairs.md)
を確認してください。

```toml
[preset.local_role_split]
model = "qwen3.8:27b-mlx"
provider = "ollama"
api = "chat_completions"
tool_protocol = "native"
planner_model = "qwen3.8:27b-mlx"
planner_provider = "ollama"
planner_think = "false"
classifier_model = "qwen3.5:4b"
classifier_provider = "ollama"
context_budget = 65536
chat_timeout_secs = 600
profile = "generic"
narration = "normal"
footer = "on"
stream = "on"
prompt_layout = "legacy"
plan_preset = "none"
```

この exact local probe が支持する小型化は classifier だけです。計測した 9B／4B 候補による planner
置換は支持しません。model digest、host、context、provider、build が変わった場合は、
[model probe](model-probe.md#役割別の計測手順)と scenario admission check を再実行してください。

構文解析した preset に未知のキーまたは不正な値がある場合、ファイル、行、
`preset.<name>.<key>` を示すエラーになります。探索パスのどこにもない名前を選んだ場合もエラーです。
名前付き preset が見つからないときに暗黙で既定値を使うことはありません。

### 組み込みの既定モデルが無いとき

`--model` も preset の `model` も設定されていない場合、CommandAgent は組み込みの
既定モデル ID を使います。Ollama サーバーにそのモデルが無いとき、起動時の provider
エラーと `--doctor` は、組み込みの既定モデルが使われたことを報告し、`ollama list` で
手元のモデルを確認すること、`commandagent --provider ollama --model "<id>"` で導入済みの
モデルを指定すること、または `.commandagent/config.toml` の preset で `model` を設定する
ことを案内します。CommandAgent はモデルを自動で pull せず、代わりのモデルも選びません。
明示した `--model` または preset の `model` では、従来の `ollama pull <model>` の案内を
維持します。

### Preset の完全性の罠

preset のマージは、`model`、`provider`、`planner_model`、`planner_provider`、
`context_budget`、`chat_timeout_secs`、`plan_preset`、`profile`、`narration`、`footer`、
`stream` の 11 フィールドが揃った時点で早期停止します。

`prompt_layout`、`api`、`tool_protocol`、`pack`、`planner_think`、
`classifier_model`、`classifier_provider`、`base_url`、`ollama_host`、`api_key_env`、
`openrouter_provider`、`classifier_disable_thinking`、`compatible_reasoning_replay`、
`num_predict`、`extends` は受け付けるキーですが、
この完全性判定には**含まれません**。優先度の高い preset が
11 個の完全性フィールドをすでに持ちながら `prompt_layout` を省略している場合、探索が停止し、
優先度の低いファイルにある同じ preset の `prompt_layout` は継承されません。`prompt_layout` を
優先度の高い同じ preset に置くか、意図した下位層まで探索されるように完全性フィールドを残してください。
受け付ける 30 キーと、早期停止条件の 11 キーを同じものと仮定しないでください。

### 分類器の思考を無効化する

`classifier_disable_thinking` は preset ごとの opt-in で、**既定は OFF** です。
`true` のとき、generic `openai-compatible` プロバイダの `ProviderRole::Classifier`
Chat Completions 呼び出し（`--model-probe` の Task 12 経路と REPL の `ambiguity.rs` 経路の
両方）に限り、トップレベルの `"chat_template_kwargs": {"enable_thinking": false}` を付け、
`provider_request` に `classifier_thinking_disabled: true` を記録し、`reasoning_effort` を送らな
いため、思考ありモデルが既存の 64 トークンの分類器上限内で答えられます。`Executor`／`Planner`、
LM Studio、OpenAI、Ollama、Gemini、Responses API は影響を受けず、設定が OFF のときは
リクエスト本文とイベントが従来とバイト完全一致します。wallet が送信を拒んだターンでは
`classifier_thinking_disabled` は付きません（`provider_request` 自体は出ます）。

`chat_template_kwargs` は vLLM／Qwen 系の拡張で、接続先サーバーが知らない可能性のある
トップレベル field です。`openai-compatible` で接続する先の一部（商用の OpenAI API など）は
未知のトップレベル field を HTTP 400 で拒否するため、既定は OFF です。この field を受け付ける
サーバーでは通常どおり HTTP 200 で成功し、接続先の endpoint がこの field を HTTP 400 で拒否
した場合に限り、その Classifier の POST 1 件が通常の非リトライのプロバイダエラーとして失敗し、
CommandAgent はこの field を外して再送しません。
分類器の応答が空で出力上限により途中で切れた場合、ルート分類器は上限を広げてあと1回だけ確認します（最大 20 秒）。この再試行は任意のプロバイダーで 1 リクエスト分のコストを追加することがあります。再確認で使える空でない応答が返る間は同じ REPL セッションで再確認を続け、再確認が空の応答を返した場合はそのセッションの残りで再確認を停止します。再確認は、セッション内で2回目のタイムアウトで停止します。思考型のルートモデルでは、ルート分類器の役割が Chat Completions の generic `openai-compatible` プロバイダを使う場合に限り、選択した preset に `classifier_disable_thinking = true` を設定してください。それ以外の場合は、ルート分類器の役割に思考しないモデルを選んでください。

### compatible の reasoning を再送する

`compatible_reasoning_replay` は、`COMMANDAGENT_COMPATIBLE_REASONING_REPLAY` 環境変数
（Issue #1103）と同じ切り替えを preset ごとに宣言する opt-in です。これにより、思考あり
モデル向けの推奨設定を `[preset.*]` の中だけで完結できます。`true` のとき、generic
`openai-compatible`（`api = "chat_completions"`）の役割が provider 自身の reasoning
ブロックを記録し、後のリクエストで変更せずに再送します（非ストリーミングと
`stream = "on"` の SSE の両方）。少なくとも 1 つの `openai-compatible` 役割を要求し、
無い場合は構成エラーです。既定は `false` です。

優先順位は固定です。`COMMANDAGENT_COMPATIBLE_REASONING_REPLAY` は、完全な空文字列以外の
値が設定されていれば勝ちます。偽の値（`0`、`false`、`off`、`no`）も、空白だけや非 UTF-8 の
バイトも同様で、いずれも off として解釈されます。未設定または完全な空文字列のときだけ
preset の宣言が決め、どちらも無ければ off です。したがって環境変数の未知の値はエラーでは
なく off です。**preset** の不正な値（クォート文字列、数値、その他の boolean でない TOML の
形）は構成エラーで、値をエコーしません。off のときはリクエスト本文とイベントが従来と
バイト完全一致し、`--doctor` と `/status` は実際に効くかどうか、出どころ（`env`、
`preset:<name>`、`default`）、および明示した要求が効かない理由（`openai-compatible` の
役割が無い、Responses API）を、思考の本文を出さずに報告します。

## トップレベルキー

`config.toml` のトップレベルで有効なキーは次の 13 個だけです。

| キー | 受け付ける値 | 対応する CLI 上書き |
| --- | --- | --- |
| `extension_root` | ディレクトリパス文字列 | `--extension-root` |
| `default_preset` | preset 名文字列 | `--preset`、`--no-preset` |
| `narration` | `"normal"` または `"quiet"` | `--quiet` が `quiet` を強制 |
| `footer` | `"on"` または `"off"` | `--footer`、`--no-footer` |
| `stream` | `"on"` または `"off"` | `--stream` |
| `prompt_layout` | `"stable"` または `"legacy"` | `--prompt-layout` |
| `plan_preset` | `"none"` または `"profile"` | `--plan-preset` |
| `lang` | `"en"` または `"ja"`。CLI Gate 1 確認カードの言語を選びます（既定 `en`、`ja*` ロケールでは `ja`） | `--lang` |
| `request_pattern` | `"off"` または `"jev"`。jev は direct の `--prompt` の依頼を判定して案内を足します | `--request-pattern` |
| `request_pattern_threshold` | `0` から `1` の数（既定 `0.8`）。jev の確信度がこれ未満なら案内を足しません | なし |
| `request_pattern_endpoint` | userinfo を含まない `http` または `https` の URL（既定 `https://api.typesafe.ai/v1/systemone`） | なし |
| `request_pattern_model` | 空白を含まない印字可能な ASCII、64 文字以内（既定 `jev-latest`） | なし |
| `request_pattern_timeout_secs` | `1` から `60` の整数（既定 `3`） | なし |

設定ファイルの探索パスで最初に見つかったトップレベル `default_preset = "<name>"` は、
`--preset` を省略したとき `[preset.<name>]` を選択します（workspace のファイルが `$HOME` より優先）。
明示した `--preset` が上書きし、`--no-preset` はその呼び出しで `default_preset` を完全に無効にします
（`--preset` とは Clap レベルの排他）。存在しない preset を指す `default_preset` は起動時に失敗し、
`--doctor` で `✗` を報告します。組み込み既定値へ黙って戻ることはありません。有効な
`default_preset` に対して CLI の上書きが役割または preset pack の衝突を起こしたときは、
エラーが `--no-preset` を案内します。値はリテラルの preset 名だけを受け付けます。
`${ENV}` 参照は展開せず、`$` を含む値は値を表示せずに拒否します。空または空白だけの値は
`$HOME` へ進まずエラーします。

明示的な `stream = "on"`（`--stream on`、preset、またはこのキー）は、
`openai-compatible` プロバイダの `chat_completions` 輸送もサーバー送信イベントの
ストリームとして運び、長いターンがアイドルのプロキシで切断されないようにします。
生のチャンクを描画するのは従来どおり stdin と stdout がともに対話型 TTY の
ときだけです。未指定または `"off"`、LM Studio、`responses` API、および
`usage_tariff` の wallet または provider-billed の wallet（`run_budget`）が
有効な実行は、いずれも単一の非ストリーミング応答のままです。`--stream` フラグは
[CLI リファレンス](cli-reference.md) を参照してください。

### System One をローカルで動かす

`request_pattern_endpoint`、`request_pattern_model`、`request_pattern_timeout_secs`
の 3 つのキーは、`--request-pattern jev` の宛先をホスト版の TypeSafe API ではなく
ローカルまたは独自の `/v1/systemone` サーバーへ向けます。未指定のときの既定
（`https://api.typesafe.ai/v1/systemone`、`jev-latest`、`3` 秒）は変わりません。
たとえば `kev.serve --run jaredpalmer/kev-4b --port 8009` に対して次のように
設定します。

```toml
request_pattern = "jev"
request_pattern_endpoint = "http://127.0.0.1:8009/v1/systemone"
request_pattern_model = "kev-4b"
request_pattern_timeout_secs = 5
```

送る側のモデル id は `jaredpalmer/kev-4b` のような `/` を含む値も受け付けますが、
応答から記録する `model` は短い識別子の形だけに限られます。サーバーは
`kev-latest`、`jev-latest`、`kev-4b` の別名に応答するので、
`request_pattern_model` にはこれらの別名を推奨します。

認証は endpoint に紐づきます。`JEV_API_KEY` は既定のホスト版 endpoint
（`api.typesafe.ai`）にだけ `Authorization: Bearer` として送られ、鍵が無ければ
何も送らずに `DEFAULT` へ退避します（fail-closed）。`request_pattern_endpoint`
がそれ以外を指すときは、`JEV_API_KEY` があっても `Authorization` の header を
付けません。`config.toml` を書き換えても鍵が他所へ流れないようにするためです。
そのため鍵の無いローカルサーバーにダミーの `JEV_API_KEY` は要りません。不正な
値は起動時にファイル・行・キー名だけを出して失敗し、値は出しません。

較正されたローカルの System One モデルは、ホスト版より低い `confidence` を
返すことがあります。`Kev-4B` は温度較正されており、正しい choice でも
`0.46`〜`0.70` になることが多く、既定の `request_pattern_threshold` の `0.8`
を下回るため案内が落ちます。そのようなモデルではしきい値を `0.45`〜`0.55`
程度に下げます。

```toml
request_pattern_threshold = 0.5
```

既定は `0.8` のままで、動かすモデルに合わせて設定します。

```toml
extension_root = "extensions"
narration = "quiet"
footer = "off"
stream = "on"
prompt_layout = "stable"
plan_preset = "none"
```

`model` などのキーは preset 内では有効ですが、トップレベルでは無効です。

> **互換性の変更。** 4 つの層（`<workspace>/.commandagent`、`<workspace>/.anvil`、
> `~/.commandagent`、`~/.anvil`）に存在する `config.toml` は、`--preset` や CLI の
> override の有無によらず、起動時にすべて構文解析されます。未知のトップレベルキー、
> 不正な TOML、読み取れないファイルは起動時のエラーになり、コマンドは非ゼロで終了します。
> `--doctor` も provider へ接続せず、Configuration の失敗として報告します。
> 以前は、そのようなファイルを黙って飛ばして優先度の低いファイルや既定値を使っていたため、
> 打ち間違いや壊れた上位ファイルに気づけませんでした。診断に出すのはファイル・行・キーだけで、
> 値は出しません。起動時に確認するのは構文・未知のトップレベルキー・読み取り失敗だけで、`${ENV}` の展開や preset の中身は、その preset を選んだときだけ検証します。報告された行を直すか削除してください。

有効な設定の解決は従来どおりです（flag、preset、設定ファイル、既定値の順で、source の表示も同じ）。
`[preset.<name>]` 以外のセクションは現在の小さなパーサーが設定として扱わず無視します。
拡張子のない legacy の `config` ファイルも、従来どおり寛容な行走査のままです。

## Pack 選択

Pack selector は `nextjs-acme@1.0.0` のように exact version を必ず含めます。
CommandAgent は `<workspace>/packs/<id>/<version>` より先に
`<extension_root>/<id>/<version>`（互換レイアウト
`<extension_root>/packs/<id>/<version>` も可）を探索します。選択ディレクトリには、読み込んだ
assist/eval の exact-byte hash と一致する `pack.sha256` が必要です。pin 不在、古い pin、
`--pack-hash` 不一致、profile/intent 不一致は run-start evidence の出力前に終了コード 2 で停止します。

```toml
extension_root = "extensions"

[preset.nextjs_acme_cagentpack]
pack = "nextjs-acme@1.0.0"
profile = "nextjs"
```

## 旧形式の拡張子なし設定

4 個の `config.toml` パスに一致する値がなければ、トップレベルの検索では次の拡張子なしファイルも
この順で確認します。

1. `<workspace>/.commandagent/config`
2. `<workspace>/.anvil/config`

旧形式の `.anvil/config` は、その名前のまま引き続きサポートされます。行単位の `key = value` 形式で、
`narration`、`footer`、`stream`、`prompt_layout`、`plan_preset` だけの fallback です。
preset はサポートしません。値はクォートあり／なしの両方を使え、`#` からコメントになります。
新しい設定では `config.toml` を推奨します。

## 環境変数

OpenAI と Anthropic のキー、および任意の `LM_STUDIO_API_TOKEN` はプロセス環境とユーザー共通の credentials store から読みます。Gemini キーは最初にプロセス環境、次に
ワークスペースの `.env` から読みます。[プロバイダ](providers.md)も参照してください。
通常のユーザー向け動作には次の環境変数も影響します。

| 環境変数 | 効果 |
| --- | --- |
| `LM_STUDIO_API_TOKEN` | LM Studio のサーバー認証を有効にした場合に任意の Bearer token を指定します。 |
| `NO_COLOR` | ANSI color を無効にします。`ANVIL_*` の別名はありません。 |
| `COMMANDAGENT_NO_FOOTER` / `ANVIL_NO_FOOTER` | 空でない値で固定 footer を無効にします。 |
| `COMMANDAGENT_NO_SPINNER` / `ANVIL_NO_SPINNER` | 空でない値で進捗 spinner を無効にします。 |
| `COMMANDAGENT_NO_MARKDOWN` / `ANVIL_NO_MARKDOWN` | 空でない値で端末 Markdown 描画を無効にします。 |
| `COMMANDAGENT_NO_INTERRUPT` / `ANVIL_NO_INTERRUPT` | 空でない値で raw mode の interrupt monitor を無効にします。 |
| `COMMANDAGENT_NO_TERMINAL_TITLE` / `ANVIL_NO_TERMINAL_TITLE` | 空でない値で Ultra phase の端末タイトル進捗を無効にします。 |
| `COMMANDAGENT_NO_BELL` / `ANVIL_NO_BELL` | 空でない値で 10 秒以上かかったコマンドの完了ベルを無効にします。 |
| `COMMANDAGENT_EVAL_EVENTS` / `ANVIL_EVAL_EVENTS` | event JSONL パスを上書きします。 |
| `COMMANDAGENT_PLAYWRIGHT_DIR` / `ANVIL_PLAYWRIGHT_DIR` | interaction probe 用 Playwright module の明示的探索ディレクトリを追加します。 |
| `COMMANDAGENT_COMPLETION_CONTRACT` / `ANVIL_COMPLETION_CONTRACT` | 外部 completion-contract パスを指定します。 |
| `COMMANDAGENT_DEV_SERVER_PROBE` / `ANVIL_DEV_SERVER_PROBE` | false 値で planner の dev-server probe を無効にします。 |
| `XDG_STATE_HOME` | 既定の state directory が使うベースを変更します。 |
| `HOME` | ユーザー設定パスと state directory fallback のホームを指定します。 |
| `LC_ALL`、次に `LANG` | spinner が UTF-8 frame を使うか決めます。 |
| `COMMANDAGENT_STEP_WALL_CLOCK_CAP_MS` / `ANVIL_STEP_WALL_CLOCK_CAP_MS` | step の時間上限をミリ秒で指定する運用向け設定です。優先順位は `--step-wall-clock-cap-secs` > この環境変数 > preset の `step_wall_clock_cap_secs` > 既定の 15 分です。値は trim して `u64` として解析し、未設定または解析不能なら次の層へ進みます。`0` も解析上は有効です。structured stage のある run は上限を stage ごとに適用し、run 全体は 上限 × stage 数 で抑えます。structured stage の無い run は step 全体で 1 つの上限を使います。 |
| `COMMANDAGENT_BASH_TIMEOUT_SECS` / `ANVIL_BASH_TIMEOUT_SECS` | model の Bash command 1 回の時間上限を秒で指定します。優先順位は `--bash-timeout-secs` > この環境変数 > preset の `bash_timeout_secs` > 180 秒です。上の step の時間上限（解釈できない値は次の指定へ進み、`0` も受け付けます）と違い、0・負数・数値でない値は 3 つのどの指定でも設定エラーになり、別の指定が優先される場合も同じです。command が step の残り時間を超えて動くことはありません。2 つのうち短い方を適用し、タイムアウトのメッセージはどちらを適用したか（`configured limit` か `time left for the step`）を示します。Bash ツールの説明には設定値が表示されます。分割して実行する 1 回の呼び出しでは、すべての部分が 1 つの上限を共有します。command の process group の process を止めるには短い猶予時間がかかるため、残り時間をわずかに超えることがあります。依存関係のインストールと検証の command は、それぞれの上限のままです。ただし 1 回の呼び出しの中で依存関係のセットアップにかかった時間は、その呼び出しの上限にも数えるため、同じ呼び出しの後の部分は残り時間が短くなるか、開始されません。 |
| `COMMANDAGENT_PACK_DIRECTORY` | 選択済み pack の directory を内部で受け渡します。手で設定せず、`--pack` または preset で指定してください。 |
| `COMMANDAGENT_PACK_ID` | 選択済み pack の ID を内部で受け渡します。手で設定せず、`--pack` または preset で指定してください。 |
| `COMMANDAGENT_PACK_VERSION` | 選択済み pack の version を内部で受け渡します。手で設定せず、`--pack` または preset で指定してください。 |
| `COMMANDAGENT_PACK_HASH` | 選択済み pack の exact-byte hash を内部で受け渡します。手で設定せず、`--pack` または preset で指定してください。 |
| `COMMANDAGENT_UX_DEMO_FAST` / `ANVIL_UX_DEMO_FAST` | 開発・デモ用に `--ux-demo` の待機を短くします。値の真偽ではなく変数の存在を判定します。 |
| `COMMANDAGENT_SYSTEM_GUIDANCE` | direct の `--prompt` の run で、provider へのすべての request の system prompt に共通の案内文を 1 つ足します。未設定・空文字なら何も変わりません。下を参照してください。 |
| `COMMANDAGENT_COMPATIBLE_REASONING_EFFORT` | OpenAI 互換の transport（`openai-compatible` と `lm-studio`）を使う role に推論の強さを宣言します。未設定・空文字なら何も送りません。下を参照してください。 |
| `COMMANDAGENT_COMPATIBLE_RETRY_REASONING_EFFORT` | 打ち切られた返答の直後の 1 回の再試行で使う推論の強さです。OpenAI 互換の transport を使う executor だけに効きます。未設定・空文字なら何も変わりません。下を参照してください。 |
| `COMMANDAGENT_COMPLETION_OBLIGATION_REVIEW` | 実験用です。`once` で、generic の編集 run が最初の通常の最終回答の前に依頼の義務を一度だけ見直します。`once_fresh` ならその見直しを独立した新しい session で行います。未設定・空文字・`off`（既定）なら何も変わりません。下を参照してください。 |
| `COMMANDAGENT_ADAPTER_CONFIG_ROOT` | operator root。ワークスペースの外にある絶対パスのディレクトリで、`profile-tools/<id>.json` と `run-budgets/<id>.json` を置きます。[operator root・profile tools・run budget](profile-tools.md) を参照してください。 |
| `COMMANDAGENT_RUN_BUDGET` | ID で run budget を選びます。宣言は `<operator root>/run-budgets/<id>.json` から読みます。未設定なら off です。[run budget](profile-tools.md#run-budget) を参照してください。 |
| `COMMANDAGENT_REQUIREMENT_PLAN` | 実験用です。`once` で、新しい generic の run が最初の実装の前に短い要求計画ノートを書きます。未設定・空文字・`off`（既定）なら何も変わりません。下を参照してください。 |
| `COMMANDAGENT_BUDGET_CLOSING` | 実験用です。`once` で、generic の direct run の反復上限の 3 回前に締めを一度だけ案内し、失敗した確認や書込みが未解決のままの final を通常の final として終わらせません。未設定・空文字・`off`（既定）なら何も変わりません。下を参照してください。 |
| `COMMANDAGENT_EARLY_LOW_BUDGET_NOTICE` | 実験用です。`once` で、generic の direct run が残り 8 回でまだ tracked file を変えていないとき、script の改良ではなく最も確からしい変更を一度だけ促します。案内だけで、gate は変えません。未設定・空文字・`off`（既定）なら何も変わりません。下を参照してください。 |

`COMMANDAGENT_EVAL_EVENTS` / `ANVIL_EVAL_EVENTS` は REPL セッションの最初の run の event
ファイルを指定します。現在の stream に `route_confirmed` が既にある場合、次の依頼は既定の
`.commandagent/runs/<new id>/events.jsonl` に回転し、回転した Gate 1 カードは確認前に新しいパスの
1 行通知を表示します。そのファイルに以前のセッションの確認済み run が残っているときは、開き直し
てからの最初の依頼がこのように回転します。同じ環境変数のまま REPL を開き直すと、そのファイル
から最初の run が復元されます。回転した run は sandbox status がある場合
`bash_sandbox_status` を 1 件だけ記録し、`run_start` は持ちません。

`COMMANDAGENT_*` 項目では現在名が優先されます。現在名がない場合だけ対応する `ANVIL_*` 名を使い、
1 回だけ非推奨警告を出します。それでも表中の旧名は、現在サポートされている正確な綴りです。

`COMMANDAGENT_PACK_*` の 4 変数は例外で、直接読み込まれ、`ANVIL_*` の旧名を持ちません。これらは
選択済み pack の内部受け渡しであり、利用者向け設定ではありません。pack の選択には `--pack` または
preset を使ってください。

`COMMANDAGENT_SYSTEM_GUIDANCE` は、共通の指示文を比べるための opt-in です。direct の `--prompt` の run の
開始時に、プロセス環境だけから 1 回読みます。`ANVIL_*` の旧名はなく、設定ファイルや `.env` からは読みません。
plan の入口、TUI、`--model-probe` はこの変数を使いません。設定すると、その run の provider へのすべての
request（各 turn、tool 呼び出し後の turn、空応答の fresh retry、native と XML の tool protocol）の
「Request guidance」block に文を 1 回ずつ載せます。`--request-pattern jev` が pattern を採用したときは、
その pattern の案内の後に「Common guidance:」の行に続けて載せます。元の依頼、profile の案内、session の履歴、
`request_pattern_resolved` event、jev を呼ぶ条件は変わりません。値は UTF-8 で 8 KiB（8192 bytes）以下、
空白だけでないことが必要です。満たさないときは、値を含めず変数名と理由だけを示すエラーで run が失敗します。
この文は通常の案内であり、tool の権限を与えたり外したりせず、検証・completion・acceptance・予算の規則も
変えません。run の secret scrub は適用されますが、値に秘密を入れないでください。

`COMMANDAGENT_COMPLETION_OBLIGATION_REVIEW` は、完了前の一度の見直しを測るための実験用 opt-in です。
既定は off で、網羅性や検証の gate ではありません。minimal loop の run の開始時に、プロセス環境だけから
1 回読みます（`ANVIL_*` の旧名・設定ファイル・`.env`・CLI flag はありません）。run の途中で変えても効きません。

- 値：未設定・空文字・空白だけ・`off` なら無効で、変数がないときとまったく同じ run になります。provider への
  request とその順序、event、停止理由、assurance は変わらず、新しい event も出ません。`once`（前後の空白を除き、
  小文字）で session 内の見直しが、`once_fresh` で下に述べる独立した session の見直しが有効になります。それ以外の
  値（`ONCE` や UTF-8 でない byte 列を含む）は、最初の request の前に、変数名は示し値は示さない固定のエラーで
  run が失敗します。
- 対象：effective profile が `generic` で、completion contract がなく、Write か Edit が成功した、plan の step ではない
  minimal loop の run です。既存のチェック（必要な path、action prompt の確認、相対 import）をすべて通った
  最初の通常の assistant final だけを、残りの loop iteration が 3 以上のときに対象にします。plan の step
  （`PlanRunStep`）、completion contract 付きの run、read-only の run、自動の
  required-artifact 完了、予算切れは延期しません。書込み後の Read は run を終わらせず、この規則は
  通常の final だけに掛かります。wall-clock の上限、cancel、既存の失敗が優先されます。
- 動作：その final を一度だけ延期し、固定の依頼を 1 回渡します。元の依頼に明記された義務を最大 5 項目で整理し、
  確認済みのものと対応づけ、未確認の重要な境界・異常系・出力形式を 1〜2 件選び、実装ではなく依頼から期待結果を
  導いて、許可済みの tool で実行し、矛盾を観測した場合だけ直すよう求めます。次の通常の final は既存のチェックを
  もう一度通り、その新しい回答で run が終わります。延期した回答は返しません。model が見直しについて何を言っても
  （「網羅した」など）、解除の条件にも阻止の条件にもなりません。二回目の依頼、iteration の追加、既存 counter の
  reset はしません。
- `once_fresh`（Issue #1123）：同じ最初の通常の final を延期しますが、見直しは独立した新しい
  `SessionSnapshot::new()` で走ります。host がその session の持つ唯一のメッセージを組み立てるため（元の依頼、
  変えたファイルの一覧と範囲・byte 上限つきの scrub 済みの変更箇所の抜粋、観測した成功した `Bash` の短い要約）、
  見直しは実装の会話履歴を見ません。fresh の session は、表示と受理の両方を絞った registry（`Read` だけ）で同じ
  model に 1 回だけ要求します（`--chat-retries` が大きくても再送せず、redirect も追わない実送信 1 回）。review の
  event には provider の自由文（response id・model id・fingerprint・service tier・finish reason）も provider 由来の
  event も出さず、構造化した duration と任意の provider trace は残します。初版は `Bash` を実行しません。`Bash`、`Write`/`Edit`、build・test・workspace の
  script は拒み「確かめていない」として報告するので、見直しが shell に届いて workspace を変えることはなく、親の
  `--allow` policy は再許可せずそのまま効かせます。助言は上限つきで scrub 済みのまま、`once` と同じ pending
  feedback の枠でメインの session に返します。拒否・時間切れは「確かめていない」、wallet の失敗は既存の gate に
  返します。新しい sandbox の仕組みは足しません。
- host の観測：依頼の後に成功した Write/Edit と、代替されていない Bash の結果を、tool の status ではなく既存の
  実行進捗の分類で数え、最後に成功した編集より古い Bash の成功は失効させます。非 zero の終了、tool error、
  policy の拒否は成功に数えず、新しい blocker にもしません。成功したコマンドは実行されたことしか示しません。
  `echo` や無関係なコマンド、誤った自作の確認のこともあり、負例の試験は非 zero が正しいこともあります。model の
  自己申告も証拠ではありません。
- event：run は `completion_obligation_review` を記録します。`phase` は `triggered`、`closed`（`reason` は
  `next_final`、別の経路で run が終わったときは `scope_exit_before_next_final`）、`skipped`（固定の理由）で、
  `iteration`、`remaining_iterations`、`prompt_version`、`successful_bash_since_latest_edit` などの数値を
  持ちます。prompt、コマンド、model の文、tool の出力、秘密値は写さず、網羅や検証の合格を示す field もありません。
  既存の event、停止理由、summary の `assurance_level=reduced`、acceptance と release の gate は変わりません。
- 費用：見直しで provider の呼び出しは通常 1〜3 回増えますが、保証はありません。model が残りの iteration を
  既存の上限まで使うこともあります。見直しで正答率が上がるかは測定されていません。

`COMMANDAGENT_REQUIREMENT_PLAN` は、実装の前に依頼の義務と小さい確認例の期待結果を model に書かせる実験用 opt-in です。
既定は off です。ノートは model 自身の未検証のメモで、host は形と大きさだけを確かめ、正しさや網羅性は保証しません。
網羅性・検証・受入の gate でもありません。minimal loop の run の開始時に、プロセス環境だけから 1 回読みます
（`ANVIL_*` の旧名・設定ファイル・`.env`・CLI flag はありません）。run の途中で変えても効きません。

- 値：未設定・空文字・空白だけ・`off` なら無効で、変数がないときとまったく同じ run になります。provider への
  request とその順序、event、停止理由、assurance は変わらず、新しい event も出ません。`once`（前後の空白を除き、
  小文字）で有効になります。それ以外の値（`ONCE` や UTF-8 でない byte 列を含む）は、最初の request の前に、
  変数名は示し値は示さない固定のエラーで run が失敗します。
- 併用不可：`COMMANDAGENT_COMPLETION_OBLIGATION_REVIEW=once` と同時に `once` にすると、最初の request の前に、
  2 つの変数名だけを示すエラーで run が失敗します。この変数が off なら、完了前の見直しは従来どおり動きます。
- 対象：effective profile が `generic` で、completion contract がなく、以前の会話の続きではない、plan の step
  ではない新しい minimal loop の run のうち、最初の request の後に loop iteration が 4 以上残るものです。plan の
  step（`PlanRunStep`）、他の profile、completion contract 付きの run、resume や後続の turn、host より前に XML の
  tool call を解析する provider の client（Ollama）の run、予算の足りない run は skip します。run の途中から有効になることはありません。
- request：最初の request にだけ固定の案内を 1 つ付けます。最初の返答の冒頭に `<requirement_plan>` の JSON block を
  書き、依頼に明記された義務を最大 5 件（`id`・`stated_requirement`・`expected_behavior`・`assumption`）、確認例を
  最大 2 件（`obligation_id`・`input_outline`・`expected_outcome`・`reason_from_request`）挙げ、期待結果は実装より
  先に依頼から決め、曖昧な点は仮定として書くよう求めます。返答はそのまま通常の作業や tool 呼び出しに進めます。
- 上限：block は UTF-8 で 8 KiB まで、正規化後のノートは 2048 文字まで、義務は 1〜5 件、例は 0〜2 件です。受け付ける
  field はこれだけで、id は重複できず、例は存在する義務を指す必要があります。block がない、返答の冒頭にない、
  JSON が壊れている・途中で切れている、未知の field、重複した id、存在しない参照、上限超過のどれでもノート全体を
  捨てます（切り詰めて残しません）。run はノートなしで続き、ノートを求め直すことはありません。
- 扱い：host は XML の tool call を取り出す前、tool を実行する前に、最初の返答から block を取り除きます。block の
  中と、閉じていない block より後ろは tool call として読みません。最初の返答に 2 つ目・入れ子・閉じていない block が
  あってもノートは不正になります。host が返答を見る前に provider の client が自分で返答の XML tool call を解析する
  場合（現状は Ollama の client だけ）は発火せず、`reason` が `provider_unsupported` の `skipped` になり、案内も
  送らず変数が off のときとまったく同じ run になります。これは制限で、Ollama は native の tool call を使う run も
  含めて全体が対象外です。LM Studio、OpenRouter などの OpenAI 互換 endpoint、OpenAI、Gemini は対象外になりません。残したノートは run の secret scrub を通り、その
  run のメモリにだけあり、session・ファイル・runtime namespace には書きません。resume や後続の turn で戻ることも
  ありません。run の後続の request には毎回ちょうど 1 つ、元の依頼の直後に、model 自身の未検証のメモであり元の
  依頼と後続のユーザー訂正が優先するという固定の見出しを付けた assistant 側の文脈として入れます。system prompt に
  つなげることはなく、依頼・tool の結果・pending feedback を置き換えません。履歴の compaction と空応答の fresh
  retry でも残り、retry は増えません。後続のユーザー入力があるとノートは古いものとして送らなくなり、計画し直しも
  しません。
- 計画だけの turn：最初の返答が正しい block だけ（tool call も他の文もない）なら、その返答は既存の iteration と
  provider 呼び出しの 1 回として数え、run は先へ進みます。iteration を足したり戻したりせず、既存の counter も
  リセットしません。失敗・timeout・cancel・予算切れはそのままです。
- event：run は `requirement_plan` を記録します。`phase` は `requested`・`captured`・`skipped`・`released`、`reason`
  は固定の語で、`prompt_version`・`iteration`・`remaining_iterations`・`obligation_count`・`example_count`・
  `note_chars`・`plan_only_turn` を持ちます。`captured` は形が正しかったという意味で、内容が正しいという意味では
  ありません。ノート・依頼・例の値・tool の出力・秘密・未知の key 名・parser のメッセージは写しません。既存の
  event、停止理由、assurance、受入と release の gate は変わらず、自作の例の成功や model の「全部確認した」で何も
  上がりません。ノートが正答を増やすかどうかは未測定です。

`COMMANDAGENT_BUDGET_CLOSING` は、generic の direct run の反復予算の末尾に向けた実験用 opt-in です。
既定は off で、検証・受入・成功の gate ではありません。minimal loop の run の開始時に、プロセス環境だけから
1 回読みます（`ANVIL_*` の旧名・設定ファイル・`.env`・CLI flag はありません）。run の途中で変えても効きません。

- 値：未設定・空文字・空白だけ・`off` なら無効で、変数がないときとまったく同じ run になります。provider への
  request とその順序、event、停止理由は変わらず、新しい状態も event も出ません。`once`（前後の空白を除き、
  小文字）で有効になります。それ以外の値（`ONCE` や UTF-8 でない byte 列を含む）は、最初の request の前に、
  変数名は示し値は示さない固定のエラーで run が失敗します。
- 対象：step kind・phase scope・recovery の義務のない minimal loop の run で、effective profile が `generic`、
  completion contract がないもの。plan の step（`PlanRunStep`）・recovery・final acceptance の repair・ほかの
  profile・completion contract のある run は状態を持たず、何も出しません。effort・model・provider・依頼の
  言葉では変わりません。
- 案内：残りの呼出しが現在の回を含めて 3 回になったとき、実際に送る request に固定の案内（prompt version 1）を
  一度だけ付けます。要旨は「残りは 3 回。新しい改善や作り直しは始めない。必要な変更が残っていれば最小限で行い、
  確認を 1 回実行する。確認が成功したら tool を呼ばずに、変えた file・実行した確認・その結果を報告して終える。
  失敗した、または実行できなかったときは成功と書かず、残っている問題を報告する」です。その request の既存の
  feedback は残り、案内はその後ろに付きます。空応答の後の fresh-session retry では案内だけが feedback になり、
  retry は従来どおり過去の履歴を送りません。案内は、送った request に含まれ、その request が client に渡された
  ときだけ記録されます（渡した後に中断されても記録され、client を呼ぶ前の cancel では記録されません）。
  run に 1 回までで、
  反復の上限が 3 以下なら出ません。tool と権限は変わりません。cancel の挙動は、その request についてだけ 1 点
  変わります。provider の呼出しが中断で先に返った後に worker が client に届いても、その request を遅れて送りません。
- 台帳：host は run の開始から、未解決の失敗を memory に保持します。実行された（policy で拒否・置換されて
  いない）Bash で、既存の execution-progress の分類が成功でないとしたものは、同じ command が後で成功したときだけ
  解除されます。recoverable error または拒否になった Write/Edit は、それに対応する後の成功だけで解除されます。
  対応とは、同じ Edit（path・`old_string`・`new_string`・`replace_all`）、同じ Write（path と内容）、または失敗した
  Edit の `new_string` を含み `old_string` を含まなくなった内容の、同じ path への Write です（`new_string` が
  `old_string` を含む Edit は Write では解除されません）。path は tools の正規化の後に成分から組み直して比べるので、
  `a//b`・`a/./b`・`a/b` は同じ対象です。`..` は解決しません。tool の層が実行前に拒否した Bash（engine 専用や
  秘密の path、引数の欠落、path の confinement、保護された path。error の型か、message の先頭の host 自身の語で
  判定します）は失敗ではなく拒否として数えます。timeout など、実行された可能性のある command の error は、command や
  出力に何が書かれていても失敗のままです。無関係な command・別の path への書込み・同じ file の別の
  Edit・Read・後に書込みがあることだけ・model の発言（「直した」「未完了」を含む）では何も解除されません。
  特定できない失敗は未解決のままです。policy で拒否された Bash は失敗にも成功にも数えず、件数だけを残します。
- guard：案内の後、既存の確認（required path・action prompt の確認・相対 import・完了前の見直し）をすべて
  通った通常の final でも、失敗が 1 件でも残っていれば、何回目の final でも返しません。回答を取り除き、
  「失敗を直して同じ確認を通すか、未完了として報告する」固定の feedback を渡し、既存の予算の中で loop を
  続けます。呼出し・反復・時間・retry は増えません。予算が尽きれば既存の予算切れの経路で run は失敗し、
  reason は既存の優先順で決まります。書込み後の Read は run を終わらせず、この規則は通常の
  final だけに掛かります。案内の前の final とその他の既存の停止は従来どおりです。
- event：run は `budget_closing` を記録します。`phase` は `notice`・`final_deferred`・`final_accepted`・
  `exhausted_after_notice`、`guard_reason` は固定の語で、`prompt_version`・`iteration`・`iteration_limit`・
  `remaining_calls`・`unresolved_bash_failures`・`unresolved_write_failures`・`resolved_failures`・
  `policy_rejected_bash`・`final_deferrals` を持ちます。provider error・timeout・max length・cancel など
  ほかの失敗では `final_accepted` も `exhausted_after_notice` も出ません。command・path・内容・model の文・
  tool の出力・秘密は写しません。
- 意味と費用：`final_accepted` は台帳に失敗が残っていなかったという意味だけです。成功した command は正常に
  終わったことしか示さず、guard は作業が正しいことの証拠ではありません。差し戻しで、変数が off のときより
  既存の予算を多く使うことがあります。案内が正答を増やすかどうかは未測定です。

この変数とは別に、既定で有効な案内が 1 つあります（この変数では切り替えられません）。completion contract のない
generic の direct run で、残りの呼出しが現在の回を含めて 3 回以下になり、workspace にすでに実際の編集があるとき、
その request に短い締めの案内を 1 回だけ付けます。案内だけで、誠実な final を保留せず、停止を強制せず、どの gate も
緩めません。この変数が未設定・空文字・`off` の run では、上のとおり案内が付きます。`once` が有効なときは新しい案内は
出ないので、1 つの run に両方が付くことはありません。案内が実際に送られた request では、`post_edit_low_budget_wrap_up`
event が 1 回記録されます。

`COMMANDAGENT_EARLY_LOW_BUDGET_NOTICE` は、上の案内とは別の、より早い案内を有効にする実験用 opt-in です。
run の開始時にプロセス環境だけから 1 回読みます（`ANVIL_*` の旧名・設定ファイル・`.env`・CLI flag は
ありません）。未設定・空文字・`off`・空白だけなら既定のままで、request・event・停止理由は何も変わりません。
`once`（前後の空白を除き、小文字）で有効になります。それ以外の値（`ONCE` や UTF-8 でない byte 列を含む）は、
最初の request の前に、変数名は示し値は示さない固定のエラーで run が失敗します。

- 対象：上の既定の案内と同じ、completion contract のない generic の direct run（step kind・phase scope・
  recovery の義務・profile tool・structured-stage のないもの）。`COMMANDAGENT_BUDGET_CLOSING=once` が有効な間は
  完全に黙るので、1 つの run に両方の opt-in 案内が付くことはありません。
- 時期：反復の上限が 8 より大きく、残りの呼出しが現在の回を含めて 8 回以下で 3 回より多い最初の request で、
  開始時の snapshot と比べて tracked file が 1 つも変わっていないときだけ出します。未追跡の追加だけの
  workspace と、差分がまったく無い workspace の両方が対象で、同じ固定文面を使うため「file を追加した」とは
  書きません。tracked file の変更がある workspace には早い案内を出さず、既定の 3 回前の案内だけを使います。
  Git の無い workspace は比較を持たないので今の挙動のままです。
- 文面と効果：固定の英語の案内で、残りの回数を正確に示し、script の改良や探索を続けるのではなく、既存 code への
  最も確からしい変更を今行い、確認を 1 回だけ実行するよう促します。案内だけで、停止を強制せず、編集を強制せず、
  誠実な final を保留せず、どの gate も緩めません。step 1（`post_edit_wrap_up`）の nudge がその request を
  所有するときは、配信済みにせず次の request に回します。
- 関係：早い案内を送った後、既定の 3 回前の案内は、その後 tracked file が変わらない限り出ません。変わった場合は
  通常の規則で一度だけ出ます。早い案内も、request が client に渡されたときだけ記録されます（client を呼ぶ前の
  cancel では記録されません）。
- event：送られた早い案内は `pre_edit_low_budget_wrap_up` を 1 回記録し、`prompt_version`・`iteration`・
  `iteration_limit`・`remaining_calls` だけを持ちます。path・内容・command・model の文・tool の出力・秘密は
  写しません。

`COMMANDAGENT_COMPATIBLE_REASONING_EFFORT` は、OpenAI 互換 server に推論の強さを指定する宣言です。
provider の client を作るときにプロセス環境だけから読みます（`ANVIL_*` の旧名はなく、設定ファイルや
`.env` からは読みません）。その client の clone・worker・通信の再試行は同じ値を送ります。CLI flag はありません。

- 適用範囲：provider が OpenAI 互換の transport に解決される role、つまり汎用の `openai-compatible` と
  `lm-studio` のすべてで、executor・planner・classifier を区別しません。Ollama native・OpenAI・Gemini の
  role には送らず、この値がそれらの role の起動を止めることもありません。
- 値：前後の空白を除いた上で `none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max` のいずれか
  （小文字）。大文字小文字や別名は変換しません。未設定・空文字・空白だけなら field を送らず、変数がない
  ときと同じ request になります。それ以外の値（`LOW`、`true`、未知の語、UTF-8 でない byte 列）は、最初の
  request の前に、変数名と許容語を示し値は示さないエラーで失敗します。
- wire：Chat Completions（`--api chat-completions`）は最上位に `"reasoning_effort": "<値>"` を、
  Responses（`--api responses`）は `"reasoning": {"effort": "<値>"}` を足します。request のほかの部分は
  変わりません。`max_tokens` と `max_output_tokens` はそのままで、OpenAI 専用の field や Ollama の
  `think` は足しません。
- 対応しない値：CommandAgent が確かめるのは自分の語彙だけです。model がどの値に対応するかを server に
  問い合わせず、model 名や host 名で特別扱いもしません。server が値を拒んだとき（たとえば model が
  持たない語への HTTP 400）は、通常の再試行しない provider エラーとして turn が失敗します。field を
  外したり、別の強さ・別の API・`think` に置き換えたりして送り直すことはしません。
- ほかの設定との関係：`--think` は今までどおり Ollama native の role だけに効き、
  `COMMANDAGENT_OPENAI_REASONING_EFFORT` は `openai` provider だけに効きます。どちらもこの変数へ
  fallback せず、この変数もそれらへ fallback しません。
- 証跡：`--doctor` は `config.compatible_reasoning_effort` に role ごとの `declared`・`omitted`・
  `not_applicable`・`invalid` を示し（互換 role が使う値が不正ならこの check は失敗します）、headless
  summary は同じ宣言を `model_metadata.compatible_reasoning_effort` に記録します。どちらも CommandAgent が
  送る内容であり、server が適用したことではありません（`server_support_verified` は `false` のまま）。
  値を送ったときは `provider_request` event に `requested_reasoning_effort`・`reasoning_effort_source`
  （`env`）・`provider_role` が加わります。

たとえば executor が OpenAI 互換、planner が Ollama native の場合：

```bash
COMMANDAGENT_COMPATIBLE_REASONING_EFFORT=low commandagent \
  --provider openai-compatible --base-url http://127.0.0.1:11434/v1 \
  --model glm-5.3-flash:cloud \
  --planner-provider ollama --planner-model <planner-model> \
  --prompt '<依頼>'
```

executor は `reasoning_effort: "low"` を送ります。Ollama の planner は自分の `--think` の設定のままで、
effort の field を受け取りません。planner も `--planner-provider openai-compatible` なら、同じ `low` を送ります。

### 打ち切られた返答の後の再試行を弱い推論にする

provider が打ち切りの印を付けた返答（`finish_reason=length` やそれに当たるもの）と、`--num-predict` に
達した返答を「打ち切られた」とします。thinking model はその上限をすべて推論に使うことがあり、同じ
request ではまた同じことが起きがちです。`COMMANDAGENT_COMPATIBLE_RETRY_REASONING_EFFORT` は、tool call の
ない打ち切られた返答の直後の request に使う、より弱い推論の強さを指定します。その request の再送は
同じ値のままで、返答が 1 つ届いた後の request は通常の強さに戻ります。

- 値：`COMMANDAGENT_COMPATIBLE_REASONING_EFFORT` と同じ語を、同じ読み方で読みます（プロセス環境のみ）。
  未設定・空文字・空白だけならどの request も変わりません。不正な値は、互換 executor を最初の request の
  前に止めます。
- **値は先に 1 回試してください。** 受け付ける値は model ごとに違い、`low` を受け付けて `medium` には
  HTTP 400 を返す model があります。その応答は run を終わらせますが、ここでは run の途中の最初の
  再試行で初めて返ってきます。
- 送るのは OpenAI 互換の transport を使う executor だけです。`COMMANDAGENT_COMPATIBLE_REASONING_EFFORT=none`
  で thinking を切っているときと、effort を照合する run budget の下では送りません。
- `--doctor` は `config.compatible_reasoning_effort` にこの値を示し、どの request にも使われないときは
  警告します。
- 終了理由も token 数も返さない server では、打ち切りを見分ける手がかりがありません。そのような返答は
  完了した返答として扱います。

## 実効設定の確認

TUI を起動して `/status` を実行してください。起動 banner と status card は、`flag`、
`preset:<name>`、`config:<file>`、推論／既定値の source、timeout source、footer、stream、
prompt layout など、主要な解決値と出所を表示します。

model、profile、layout、timeout、表示 mode が想定外の場合、診断前にこの表示を確認してください。
この表示は API キーを表示しません。設定の診断でもキー値を表示しないでください。
