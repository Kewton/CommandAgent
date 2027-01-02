# プロバイダ

[English](../en/providers.md) | [ガイド目次](../README.md)

CommandAgent は実行役割と planner 役割を分けられます。`--provider` と `--model` は実行を設定し、
`--planner-provider` と `--planner-model` は planning を設定します。プロバイダが同じ場合、
上書きしなければ planner は実行モデルを継承します。

## 役割別の model 選択

parameter 数だけから役割別の推奨を決めないでください。固定の
[役割別 model probe](model-probe.md#役割別の計測手順)で executor、planner、classifier を
組として測り、その後に必須 smoke と full scenario check を実行します。classifier には model 用の
CLI flag がないため、選択 preset の `classifier_model` と `classifier_provider` で設定します。

2026-08-22 に実測した exact local Ollama setup で推奨できる開始構成は、executor と planner に
`qwen3.8:27b-mlx`、classifier に `qwen3.5:4b` を使う組です。4B classifier は対象 arm の
4/4 task を完了し、最終 hybrid で 176〜304 ms でした。小型 planner は推奨しません。warm 9B は
27B より遅く、4B は planner JSON 契約が 1/2 でした。
[実測記録と exact model digest](../model-probe-results/2026-08-22-local-role-pairs.md)を参照してください。

これは digest、host、context、build に依存する probe/smoke の開始点であり、built-in default や
universal quality tier ではありません。いずれかが変わった場合は採用前に再計測してください。

## プロバイダ対応表

| プロバイダ | CLI 値 | 必要なキー | 取得／セットアップ先 | CommandAgent の endpoint | 設定方法 |
| --- | --- | --- | --- | --- | --- |
| Ollama | `ollama` | ローカルサーバーでは不要 | [Ollama quickstart](https://docs.ollama.com/quickstart) | `--ollama-host`、既定値 `http://localhost:11434`。`/api/chat` を付加 | `--provider ollama --model <model-id>` |
| LM Studio | `lm-studio` | 既定では不要。サーバー認証時は `LM_STUDIO_API_TOKEN` | [LM Studio local server](https://lmstudio.ai/docs/developer/core/server) | `--lm-studio-host`、既定値 `http://localhost:1234`。OpenAI 互換の `/v1` ルートを付加 | `--provider lm-studio --model <model-id>` |
| 汎用 OpenAI 互換 | `openai-compatible` | 既定では不要。認証時は `--api-key-env` で指定したプロセス環境変数 | server または gateway のドキュメント | 明示した `--base-url`。末尾の任意の `/v1` は正規化 | `--provider openai-compatible --base-url <url> --model <model-id>` |
| CommandInfer | `commandinfer`（preset provider。OpenAI 互換 transport） | 既定では不要。認証時は `api_key_env` で指定したプロセス環境変数 | [CommandInfer](https://github.com/Kewton/CommandInfer) | `COMMANDINFER_BASE_URL` または明示した `base_url`。`/v1/models` を交渉 | `provider = "commandinfer"` の preset に `base_url` と任意の `model` / `context_budget` |
| OpenAI | `openai` | `OPENAI_API_KEY` | [OpenAI API キーの作成](https://platform.openai.com/api-keys) | 固定の `https://api.openai.com`。明示 `--api chat-completions`（既定）または `--api responses` | ユーザー credentials store またはプロセス環境 |
| Gemini | `gemini` | `GEMINI_API_KEY` | [Google AI Studio で Gemini API キーを作成](https://aistudio.google.com/app/apikey) | 固定の Google Generative Language endpoint | ユーザー credentials store、プロセス環境、または非推奨のワークスペース `.env` |
| Anthropic | `anthropic` | `ANTHROPIC_API_KEY` | [Messages API のドキュメント](https://docs.anthropic.com/en/api/messages) | 固定の `https://api.anthropic.com`。`anthropic-version: 2023-06-01` を付けた `/v1/messages` | ユーザー credentials store またはプロセス環境 |

Google の一部 client library と異なり、CommandAgent は `GOOGLE_API_KEY` を
`GEMINI_API_KEY` の代わりに受け付けません。planner と実行で異なるクラウドプロバイダを使う場合、
両方の必要キーを設定し、planner model を明示してください。

## 認証情報の設定

`OPENAI_API_KEY`、`GEMINI_API_KEY`、`ANTHROPIC_API_KEY`、`LM_STUDIO_API_TOKEN`、および
`--api-key-env` または preset の `api_key_env` で指定した変数は、プロセス環境、ユーザー共通の
credentials store
`~/.commandagent/credentials.env`、（Gemini に限る一時的なフォールバックとして）workspace
`.env` の順に解決します。プロセス環境の値は常に store を上書きします。キー値をコマンド引数や
preset から受け付けることはありません。

`LM_STUDIO_API_TOKEN` は任意で、同じ解決順から読みます。既定の認証なしローカルサーバーでは
未設定のままにし、LM Studio の Require Authentication を有効にした場合だけ設定してください。
GUI サーバーの LM Studio model discovery はプロセス環境だけを読みます。
`~/.commandagent/credentials.env` だけに存在する token はその discovery には使われません。

汎用 provider は key の値を引数や preset から受け付けません。`--api-key-env <NAME>` または
preset の `api_key_env = "NAME"` には任意の認証情報変数名だけを指定します。認証なし server
では省略してください。

### ユーザー共通の credentials store

オプトインの store は `~/.commandagent/credentials.env` です。ファイルが存在しない場合は
プロセス環境へ従来どおりフォールバックします。1 行 1 個の `KEY=VALUE` を書き、空行と `#`
で始まる行は無視され、空白は trim され、前後を囲むクォート 1 組が取り除かれます。シェル専用の
`export` prefix は付けず、値はシェル式として展開されません。

Unix では、store は現在のユーザーが所有し mode `0600` の通常ファイルで、現在のユーザーが所有し
mode `0700` の実ディレクトリ `~/.commandagent` の中に置きます。symlink、通常ファイル以外、
hard link、group または other からアクセス可能なファイル（`mode & 0o077 != 0`）、group または
other が書き込める親ディレクトリは拒否され、`commandagent --doctor`（`credentials.store`、`✗`）
に表示されます。`~/.commandagent` が symlink またはディレクトリでない場合は、中を読まずに
store を無視し、通常実行はプロセス環境だけで動き、`--doctor` は警告を出します。

store の値は 4 層で守られます。OS の読み取り sandbox が `.commandagent/credentials.env` を
拒否し（macOS Seatbelt と Linux Landlock）、tool の path guard が Read/Write/Edit/Glob/Grep/
Bash での直接参照を拒否し、起動時の秘密の登録が空でない値をすべて（custom `api_key_env` を
含む）登録してログ・Gate 1 カード・Acceptance Sheet から伏せ、上記の permission・所有者・
symlink 検査が store の衛生を保ちます。

CommandAgent は起動時に store を 1 回だけ読みます。ファイルを編集したら CommandAgent
（REPL と GUI サーバーを含む）を起動し直してください。GUI サーバー起動中に追加したキーは、
委任された CLI の子が自分の起動時に読みますが、GUI サーバーの投影 catalog は再起動までそれを
知りません。store または合わせた秘密の catalog が上限を超えた場合、CLI は起動を拒否し、GUI は
投影内容を伏せ（withheld）、`--doctor` は失敗を報告します。

### シェル環境

CommandAgent を起動するシェルへキーを export します。

```bash
export OPENAI_API_KEY="<secret>"
# または
export GEMINI_API_KEY="<secret>"

commandagent --provider openai --api responses --model <openai-model-id>
```

共有画面や採取されるログで値を確認するために、`echo $OPENAI_API_KEY`、`env`、`printenv`、
shell trace を実行しないでください。起動後は `/status` で実効 provider と model の設定を確認できます。
キーは表示されません。

### ワークスペースの `.env`（非推奨フォールバック）

Gemini に限り、当面 `<workspace>/.env` へのフォールバックが残ります。workspace は正規化した
`--cwd` または現在のディレクトリです。

```dotenv
GEMINI_API_KEY=<secret>
```

このフォールバックは非推奨です。`~/.commandagent/credentials.env` またはプロセス環境を優先して
ください。executor・planner・classifier のいずれかが Gemini で、そのキーが workspace `.env`
から来た場合、`--doctor` の Gemini キー検査に非推奨の文が付き、対話型 REPL は起動時に stderr へ
1 回だけ通知を出します。非対話の stdout や `--summary-json` へ別行として出すことはありません。
Unix 系システムでは所有者だけにファイルを許可してください。

```bash
chmod 600 .env
```

このリポジトリでは `.env` を ignore していますが、commit 前に各ワークスペースの ignore rule を
確認してください。キー値を commit、貼り付け、記録、画面表示しないでください。露出した場合は
プロバイダ側で revoke して交換してください。

## OpenAI モデルID

GPT-5.6では厳密な階級ID `gpt-5.6-luna`、`gpt-5.6-terra`、`gpt-5.6-sol`を
使います。曖昧なalias `gpt-5.6`は要求階級を保存せずSolへrouteされるため拒否します。
Terraでは`-latest`のような発明suffixも拒否し、厳密IDまたはprovider公開の
`gpt-5.6-terra-YYYY-MM-DD` snapshot形だけを受理します。反復可能な比較では、公開されているなら
snapshot-qualified IDを優先してください。CommandAgentは要求model ID、返却model ID、
`system_fingerprint`をprovider turn eventへ記録し、資格情報を露出せずendpoint driftを監査可能にします。

OpenAI Chat Completions の reasoning effort は明示指定時だけ有効です。必要な場合だけ
`COMMANDAGENT_OPENAI_REASONING_EFFORT` をプロセス環境に設定してください。未設定または空文字なら
CommandAgent は request に制御値を含めず、model 別の既定値も合成しません。Responses では同じ宣言を
`reasoning.effort` として送ります。

API 選択も宣言だけで決まります。省略時は Chat Completions で、モデル名から API を推測しません。
Responses の native-tool turnでは、providerが返したreasoning output itemを保持し、同一runの後続
function outputとともに再送します。response ID、service tier、cached input token、reasoning token数は
provider turn eventへ記録します。

`gpt-5.6` alias の拒否は、組み込み OpenAI provider を使うすべての役割、すなわち executor、
planner、classifier に適用されます。これは組み込み OpenAI provider に対する検査であり、model ID を
そのまま転送する汎用 `openai-compatible` transport には適用しません。REPL では `/model <id>` と
`/provider openai` への切替が、新しい選択を適用する前に executor の検査を再実行します。

## Anthropic（Claude）

組み込みの `anthropic` プロバイダは、固定の `https://api.anthropic.com/v1/messages` の
Messages API を呼びます。各要求は固定の `anthropic-version: 2023-06-01` ヘッダーと、API が
必須とする `max_tokens`（`num_predict` から取得、既定 `8192`）を送ります。base URL は環境変数や
フラグで変更できないため、run を別のホストへ向けることはできません。

ネイティブの tool use は、assistant の呼び出しを `tool_use` block に、tool の結果を
`tool_result` block に対応付けます。`--tool-protocol text` では `tools` field を送らず、
どちらも平文にします。Messages API は `tools` 宣言なしの `tool_use`／`tool_result` block を
拒否するためです。直後に `tool_result` が続かない `tool_use` を持つ中断された履歴も平文に落とします。
system と developer のメッセージは top-level の `system` prompt へまとめます。

Anthropic には組み込みの既定 model がありません。役割が明示の model なしで Anthropic に解決された
場合、要求を送る前に起動が拒否されます。Anthropic を使う各役割に `--model <claude-model>` を渡すか、
preset の `model` を設定してください。このプロバイダは `--api responses` と組み合わせられません。
OpenAI の役割には既定の Chat Completions を使ってください。`--think` は従来どおり Ollama 専用の
検査のままです。streaming は実装しないため、1 turn は単一の非 streaming 応答を使います。

`ANTHROPIC_API_KEY` はプロセス環境、次に `~/.commandagent/credentials.env` から読みます。
非推奨のワークスペース `.env` フォールバックは Anthropic には使いません。
`commandagent --doctor` はキーの有無と出所を表示し、キーと固定 version を付けて
`GET /v1/models` を probe します。`--offline` のときは送らずに未実施として報告します。キーは
doctor の JSON、エラー案内、Gate 1 カード、Acceptance Sheet のどこにも表示しません。

## LM Studio のサーバーとモデル

LM Studio の Developer タブまたは `lms` でサーバーを起動し、`/v1/models` が返す正確な
モデルIDを指定します。

```bash
lms server start
curl http://localhost:1234/v1/models
commandagent --provider lm-studio --model <model-id> \
  --lm-studio-host http://localhost:1234
```

host には `http://localhost:1234` と `http://localhost:1234/v1` のどちらも指定でき、
任意の `/v1` 接尾辞は CommandAgent が正規化します。既定は Chat Completions です。
LM Studio の Responses endpoint を使う場合は `--api responses` を指定します。native function
tool は既定で有効です。構造化 tool call が安定しないモデルを測定する場合は
`--tool-protocol text` を使用してください。

現在、LM Studio provider turn は非ストリーミング経路を使います。REPL で `--stream on` でも
機能は維持されますが、出力は provider turn 完了後に描画されます。

## 汎用 OpenAI 互換 server

vLLM、llama.cpp、Ollama の OpenAI 互換 endpoint、または互換性のある社内 gateway では汎用
provider を使います。server root または `/v1` URL を指定すると、末尾の任意の `/v1` を正規化し、
選択した Chat Completions または Responses route を付加します。既定は Chat Completions です。

```bash
export VLLM_API_KEY="<secret>" # 認証なし server では省略
commandagent --provider openai-compatible \
  --base-url http://localhost:8000/v1 \
  --api-key-env VLLM_API_KEY \
  --model <served-model-id>
```

secret を保存せず、同じ設定を preset に置けます。

```toml
[preset.gateway]
model = "<served-model-id>"
provider = "openai-compatible"
base_url = "https://gateway.example.com/v1"
api_key_env = "GATEWAY_API_KEY"
```

base URL は HTTP または HTTPS に限定し、credential、query、fragment を含められません。診断には
設定した環境変数名を記録しますが、その値は redact され event に書き込まれません。native function
tool と既存の検証済み text/XML fallback を利用できます。互換 server または model が structured
tool call を安定して実装しない場合は `--tool-protocol text` を使ってください。既定では provider
turn は単一の非ストリーミング応答のままです。明示的な `stream = "on"`（`--stream on`、preset、
設定ファイルの stream キー）を指定した場合だけ、`chat_completions` 輸送もサーバー送信
イベントのストリームとして運び、長いターンがアイドルのプロキシで切断されないようにします。
未指定または `"off"`、`responses` API、および `usage_tariff` の wallet または
provider-billed の wallet（`run_budget`）が有効な実行は、いずれも単一の
非ストリーミング応答のままです。生のチャンクを描画するのは stdin と stdout がともに
対話型 TTY のときだけです。Escape/Ctrl-C provider cancellation 境界はどちらの経路でも
維持されます。

LM Studio は同じ transport を既存の `lm-studio`、`--lm-studio-host`、
`LM_STUDIO_API_TOKEN` 名で使います。これらは後方互換のまま維持され、汎用形式へ自動変換されません。

対話型の `/provider` が受け付けるのは `ollama`、`lm-studio`、`openai`、`gemini`、`anthropic` の
5 名だけで、この汎用 provider は選べません。役割に設定するには `--provider`、`--base-url`、
`--api-key-env`、または preset を使い、変更する場合は CommandAgent を再起動してください。
executor、planner、classifier のいずれかが `openai-compatible` に解決される場合、その base URL が
必要です。

### OpenRouter の provider routing

preset の `openrouter_provider` で OpenRouter の provider routing を宣言できます。1 行の inline
table で、受け付ける key は `only`、`order`、`allow_fallbacks` の 3 つだけです。CommandAgent は
宣言した key だけを Chat Completions / Responses の request のトップレベル `provider` object として
送るため、中継は不要です。鍵の値はプロセス環境に置き、preset には変数名だけを書きます。

```toml
[preset.glm_openrouter]
provider = "openai-compatible"
model = "z-ai/glm-5.3-flash"
base_url = "https://openrouter.ai/api/v1"
api_key_env = "OPENROUTER_API_KEY"
api = "chat_completions"
tool_protocol = "native"
openrouter_provider = { only = ["open-inference/fp4"], allow_fallbacks = false }
```

- `only` は許可する provider の範囲、`order` は優先順です。互いに書き換えず、配列の順序と値も
  書いたとおりに送ります。どちらも重複のない 1〜32 件の slug の配列で、slug は英数字・`-`・`_`・`.`
  の非空 segment を `/` で連結した 128 bytes 以下の文字列です。実在 provider の一覧は持ちません。
- `allow_fallbacks` は書いたときだけ送り、省略時に補完しません。
- base slug と variant slug は別の指定です。`open-inference` は OpenInference の全 variant を許し、
  `open-inference/fp4` は fp4 variant だけを指します。`only = ["open-inference"], allow_fallbacks = false`
  が、同じ object を足す中継と同値です。
- routing の値では `${ENV}` を展開しません。未知 key、型違い、空配列、不正・重複 slug、制御文字は
  設定エラーになり、file・line・key は示しますが値は表示しません。
- routing を送るのは `openai-compatible` に解決された executor・planner・classifier の役割だけで、
  LM Studio、Ollama native、OpenAI、Gemini の役割には送りません。`openai-compatible` の役割が
  1 つも無い preset で routing を宣言すると、request の前に失敗します。routing は client 構築時に
  固定し、clone・retry・native / text の tool turn でも同じ object を送ります。HTTP 400 / 404 などの
  拒否は失敗のままで、routing を外して再送しません。
- 子 preset や優先順位の高い config file は table 全体を置き換え、継承元の table と key 単位では
  merge しません。`openrouter_provider = {}` は継承した routing を解除し、`provider` key を送りません。
- reasoning effort は変わらず、`COMMANDAGENT_COMPATIBLE_REASONING_EFFORT=low` などと併用できます。

### tool loop をまたいで reasoning を replay する

互換サーバーの model（OpenRouter の Qwen や Claude など）は、assistant メッセージに自身の思考を
返すことがあります。Chat Completions client はその思考を記録し、同じ assistant メッセージに付け直して
同一 run の後続 request すべてで送り返せるため、model は turn ごとに思考を失わずに tool call を
またいで考えられます。

これは opt-in で、**既定は off** です。

```bash
export COMMANDAGENT_COMPATIBLE_REASONING_REPLAY=1
```

`1`、`true`、`on`、`yes`（大文字小文字を問わない）で on になり、それ以外（未設定・空文字を含む）は
off のままです。off のときは何も記録・付与・送信せず、LM Studio とほかの互換サーバーの request body は
この設定ができる前とバイト単位で同じです。

範囲:

- reasoning を replay するのは汎用 **`openai-compatible`** transport だけです。LM Studio、Ollama
  native、OpenAI、Gemini の役割は設定が on でも replay しません。
- 応答に `choices[0].message.reasoning_details` があればそれを、無ければ `reasoning` または
  `reasoning_content` の文字列を読きます。配列は受け取った生の JSON バイトのまま（キー順・空白・
  エスケープも保って）、同じ順で block ごとに付け直し、request の `messages` は 1 本だけになります。
  文字列だけのときは、届いたのと同じ欄名でそのまま返します。`reasoning_details` があればそれが優先で、
  空配列・`null`・その他の形は何も返さず文字列へ fallback しません。block は書き換えも content としての
  描画もしません。
- 対象は **Chat Completions だけ**で、Responses の経路は変わりません。
- その turn の輸送は[設定](configuration.md)の規則に従います。既定では単一の
  non-streaming 応答のままで、wallet なしの明示的な `stream = "on"` のときだけ
  サーバー送信イベントとして運びます。replay は streamed の応答にも適用し、各 chunk の
  `choices[0].delta` から読みます。同じ `index` で分割して届いた断片は、すべてが
  `type`・`text`・`format`・`index` 以外の項目を持たない `reasoning.text` の増分で、
  `text` が文字列、`type` と `format` が食い違わないときに限り、`text` を届いた順に連結して
  1 つの block（`type`、`text`、`format`、`index`）にまとめ、1 回だけ replay します。
  それ以外の繰り返し `index` は丸ごと外し、外した断片は
  `reasoning_replay_dropped_blocks` と `reasoning_replay_dropped_types` に数えます。

replay と **provider 請求の run budget（wallet）** はこの経路で同時に使えます。wallet の経路では
request body を予約・送信の前に再シリアライズしなくなりました。replay する block を含む生のバイトが
`BudgetedBody::from_bytes` を通るため、予約するバイト・送るバイト・ledger の `body_sha256` は同一です。
予約の `input_bound` はそのバイトを数えるため、replay する block のバイトも bound に入ります。replay off、
または wallet なしのときの request body は、この設定ができる前とバイト単位で同じです。（Issue #1124 より前は
この組み合わせを `reason: "compatible_reasoning_replay_with_run_budget"` /
`reason: "exact_json_with_run_budget"` で拒否していましたが、その拒否は無くなりました。）

replay と reasoning effort は独立です。`COMMANDAGENT_COMPATIBLE_REASONING_EFFORT`（または preset の値）
が `none` 以外でも replay する block と一緒に送り、`none` は今まで通り動きます。

思考は文章ではなく不透明な harness の状態として扱います。assistant の content、TUI、tool feedback、
event、run trace には出しません。event は数と block の型だけを記録します。既存の free-value の scrub
が変えてしまう block は書き換えて送れないため replay から外します。これは応答を parse したときと、
各 send の直前に再度行うので、その間に登録された値でもその block を外します。その応答の
`provider_response` event に `reasoning_replay_blocks`、`reasoning_replay_dropped_blocks`、外した
block がある場合は `reasoning_replay_dropped_types` を足し、send の直前にだけ外した block はその
request の `provider_request` event に `reasoning_replay_send_dropped_blocks` と
`reasoning_replay_send_dropped_types` として記録します。外した型は既知の型か固定名 `unknown` だけで（登録値と重なる型名も `unknown`）、
block 自身の自由記述の型名は出しません。同じキーを繰り返す block は両方の境界で丸ごと外します。
replay する client の request event には数と型の両欄が 0 でも必ず載ります。reasoning の文は記録しません。

session には assistant メッセージが持っていた block の数（`reasoning_unsaved_blocks`）だけを保存し、
本文は保存しないため、resume した run は replay しません。読み込んだ session を再保存しても件数は保たれ、
次の request が `reasoning_replay_unsaved_blocks` として報告します。replay on の履歴を replay off の
client に渡しても何も送りません。replay するバイトは送る JSON テキストの長さとして compaction の予算に
数えます。compaction は assistant メッセージの
reasoning をその tool call の組と一緒にだけ消し、reasoning だけを消すことはありません。compaction は assistant メッセージの reasoning をその tool call の組と
一緒にだけ消し、reasoning だけを消すことはありません。

`commandagent --doctor` の `config.openrouter_provider_routing` は、要求した object、宣言元の
preset、送信する役割を `server_support_verified: false` とともに表示し、この check は request を
送りません。routing を宣言すると `provider_request` に `requested_provider`、
`provider_routing_source`、`provider_role` が加わり、成功 (2xx) した応答 body ごとに
`openrouter_provider_observed` event を記録します。`response_provider` は応答のトップレベル
`provider` field を upstream の申告のまま記録したもの（`response_provider_status: "reported"`）で、
記録できない場合は null と `missing`・`invalid`・`unparseable` のいずれかになります。この field は
upstream 自身の申告で独立した証明ではなく、公開 schema では任意項目です。要求した routing や
transport 名から補完することはなく、provider 名だけで fp4 などの variant が使われたことは証明
できません。routing を指定しなければ、request と event は従来のままです。

### オンデマンド vLLM / CommandInfer

vLLM サーバーや [CommandInfer](https://github.com/Kewton/CommandInfer) のような
オンデマンド起動の backend は OpenAI 互換 endpoint を公開するため、起動するサーバーに
追従する preset を 1 つ用意できます。endpoint、model、budget は `${ENV}` 参照にし、
key は値ではなく変数名だけを書きます。

```toml
[preset.vllm_on_demand]
provider = "openai-compatible"
base_url = "${VLLM_BASE_URL}"
model = "${VLLM_SERVED_MODEL}"
context_budget = "${VLLM_CONTEXT_BUDGET}"
api_key_env = "VLLM_API_KEY"
chat_timeout_secs = 300
tool_protocol = "native"
```

```bash
export VLLM_BASE_URL="<vllm-base-url>"
export VLLM_SERVED_MODEL="<served-model-name>"
export VLLM_CONTEXT_BUDGET="<context-budget>"
commandagent --preset vllm_on_demand --doctor
```

server が認証を要求する場合は `VLLM_API_KEY` をプロセス環境に設定し、認証なしの
server では `api_key_env` を省略してください。変数名だけを書いて値がないと `--doctor` は
key check の失敗を報告します。preset が保持するのは変数名だけで、key の値は保存しません。

- `model` は Hugging Face の repo ID そのものではなく、vLLM の `--served-model-name` に
  合わせます。サーバーが公開していない repo ID は `/v1/models` に現れず、`--doctor` は
  absent として報告します。
- `context_budget` はサーバーの `--max-model-len` より小さくし、output token の余白を
  残します。CommandAgent の既定値は `65536` で、単一 GPU の `max_model_len` を超えることが
  あります。上の preset では明示的に設定します。
- `chat_timeout_secs` の remote の既定値は `180` です。重い生成 turn では `300`〜`600` などへ
  上げてください。`openai-compatible` は remote provider に解決されるため、loopback の
  base URL でもこの既定値が適用されます。
- thinking model を vLLM の `--reasoning-parser` で動かすときは、
  `COMMANDAGENT_COMPATIBLE_REASONING_REPLAY=1` で opt in すると、tool loop をまたいで
  reasoning を replay します（Chat Completions のみ、既定は off）。server や model が
  structured tool call を安定して実装しない場合は `--tool-protocol text` を fallback として
  使ってください。
- 変更を伴う task の前に `commandagent --doctor` を実行してください。`/v1/models` を呼び、
  endpoint に到達できるか、設定した `model` が見えるかを報告します。

#### CommandInfer の自動交渉

CommandInfer は preset の `provider = "commandinfer"` で明示するか、
`COMMANDINFER_BASE_URL` から `openai-compatible` の base URL を組み立てることで宣言します。
URL の形や model 名からは判定しません。CommandInfer の宣言はプロセスごとに 1 回だけ
短い timeout で `/v1/models` を probe します。

- server が `max_model_len` を報告した場合、自動の `context_budget` は
  `headroom = clamp(max_model_len / 4, 1024, 8192)` として
  `min(65536, max_model_len - headroom)` です。`max_model_len` がない場合は従来の解決を
  維持し、`--doctor` が未報告と表示します。budget は executor と planner の CommandInfer
  model のうち最小の `max_model_len` を使い、classifier の model は除外します。
- 明示した `context_budget`（flag または preset）が `max_model_len` を超える場合は error で
  拒否します。`max_model_len - headroom` から `max_model_len` の間の値は変更せずに受け付け、
  `--doctor` は output margin が推奨 headroom より小さいことを警告します。`context_budget`
  は run 全体で 1 つの値であり、CommandInfer role で交渉した clamp は別 provider の role にも
  適用されます。`--doctor` は `run-wide context_budget` として報告します。
- loopback の CommandInfer provider は `chat_timeout_secs` の既定値を `600` にします。
  明示値が優先です。remote host は remote の既定値のままです。
- `--init-config`、`--init`、`--doctor` は `COMMANDINFER_BASE_URL` から CommandInfer を
  検出し、URL や認証情報を表示せずに交渉した model と安全な `context_budget` を報告します。
  `--init` と `--init-config` は `provider = "commandinfer"` の preset を
  `base_url = "${COMMANDINFER_BASE_URL}"` で書き、URL の値は書き込まず、既存の config は
  上書きしません。`--offline` は非 loopback host を probe せず、不正または認証情報を含む
  URL は値を echo せずに拒否します。
- probe の失敗（接続拒否、timeout、非 2xx、解釈できない JSON、起動中の server）は run を
  失敗させません。host 種別だけの警告を 1 回出し、設定した model と context budget を
  維持します。`--doctor` は URL ではなく host 種別（`loopback` または `remote`）を報告します。
- 継承元をたどった先が組み込み既定の model である role だけが、probe が返す自動の最初の
  model を使えます。preset や CLI flag で指定した model と、それを継承した role（たとえば
  preset `model` を継承する planner や classifier）は、最初に提供された model に置き換え
  られません。
- REPL の `/model <id>` は、親から model を継承している planner と classifier にも適用され
  ます。自動交渉された model を継承している role も対象です。preset や flag で固定した
  role は自身の model を維持します。
- `${VLLM_BASE_URL}` と `${VLLM_CONTEXT_BUDGET}` を使う既存の `openai-compatible` preset は
  変更なく動きます。

```toml
[preset.commandinfer]
provider = "commandinfer"
base_url = "${COMMANDINFER_BASE_URL}"
api_key_env = "VLLM_API_KEY"
```

`/v1/models` の probe は認証情報を送らないため、認証を要求する server（401/403）は交渉されません。
`api_key_env` は後続の chat request にだけ適用されます。次の 3 条件がすべて揃う場合は、probe を
送らず、警告も出しません。

- `api_key_env` が指す変数に空白でない値がある（プロセス環境、または credentials store）
- この接続を使う role のどれも、probe が返す最初の model に従わない（model が preset や flag で
  指定されているか、指定された model を継承している）
- `context_budget` が設定されている（flag または preset）

このとき `--doctor` は CommandInfer negotiation を `probe skipped`（pass、JSON の
`details.probe_skipped: true`）と報告します。model と budget は、probe が拒否された場合と同じです。
probe を送らないため、`context_budget` が server の `max_model_len` を超えていても起動時の error
にはなりません。認証が不要な server でも、鍵を設定して 3 条件が揃えば同じです。書き込まれた
`base_url = "${COMMANDINFER_BASE_URL}"` は URL そのものではなく参照であり、次の起動でも
環境に `COMMANDINFER_BASE_URL` が必要です。ない場合、`COMMANDINFER_BASE_URL` が設定されて
いないため config の解決が停止します。

#### オンデマンド backend の cold-start 待機

CommandInfer のようなオンデマンド backend は、vLLM worker や model の読み込みが終わるまで
`503 Service Unavailable`（または `502`/`504`、起動中の接続拒否）を返すことがあります。
preset に `cold_start_timeout_secs`（正の整数、秒）を設定すると有効になります（CLI flag は
ありません）。

```toml
[preset.commandinfer]
provider = "commandinfer"
base_url = "${COMMANDINFER_BASE_URL}"
cold_start_timeout_secs = 120
```

- 通常の `openai-compatible` preset では cold-start 待機は既定で無効で、宣言された
  CommandInfer 設定では 120 秒の上限で自動有効になります。`--chat-retries` の既定値は
  変わりません。`--chat-retries 0` は cold-start 待機も無効にします（cold-start 専用の
  budget はありません）。
- 待機中は HTTP `503`/`502`/`504` と、cold-start mode のときだけ接続拒否を、上限付きの
  backoff で再試行します。`503`/`502`/`504` の数値 `Retry-After` header を尊重します。
  待機は上限、残りの provider call / step 時間、キャンセルで制限されます。
- HTTP `429` は従来の `--chat-retries` の扱いのままで、その他の再試行可能 status も既存の
  振る舞いのままです。Ollama、OpenAI、Gemini、Anthropic、および preset key を設定しない
  LM Studio は従来の再試行の振る舞いを変えません。
- `400`、`401`、`404` などの恒久的な client error は即座に失敗し、再試行されず、行動可能な
  エラーメッセージと typed event を記録します。
- `SIGINT` や REPL の Escape / キャンセルは cold-start 待機を速やかに中断します。
- 待機中は TUI の footer / activity 表示と `events.jsonl` の
  `provider_cold_start_wait`、`provider_cold_start_exhausted`、
  `provider_cold_start_permanent_failure` で確認できます。これらの event が持つのは
  `status`、`waited_secs`、`attempt`、`ceiling_secs` だけで、URL や認証情報は含みません。
- 起動時の `/v1/models` probe が server の warming 中に失敗し、role の継承チェーンが
  組み込み既定の model のままだった場合、最初の model を使う request は何かを表示する前に
  同じ cold-start 上限の中で `/v1/models` を再読込みし、最初に書き込み可能な報告済み model を
  解決します。headless では run guard と preflight の後、dispatch の前に、REPL では model を
  使う各 request の開始時に（ルーティングと Gate 1 card の前に）行います。card、progress
  表示、結果、`--summary-json` は実際に送る model を表示します。preset、flag、`/model` で
  選んだ model とそれを継承する role はこの再読込みを行いません。`--run-plan` と
  `--run-ultra-plan` は保存した plan を先に読んで検査します。使えない file はすぐに報告し、
  `report` step だけ（`expected_paths` と `verify` なし）の step plan は待たずに実行します。待機中、REPL は
  CommandInfer サーバーの model 一覧を待っていることと Ctrl-C で待機を止めることを表示し、
  待機が上限に達したときは prompt に戻って次の手順（サーバーを起動するか `/model` で model を
  選ぶ）を表示します。この再読込みは model ID だけを補正し、その `max_model_len` は
  `context_budget` の変更に使いません。`/provider` で executor だけが移る場合も、固定された
  planner に model が選ばれていなければこの状態のままで、配信中の model を解決して表示します
  （model source は `default:planner` になります）。

## Ollama のホストとモデル

Ollama には実行中の HTTP サーバーとローカルで利用可能なモデルが必要です。既定アドレスへの
ローカル API アクセスには API キーが不要です。CommandAgent は解決後の `context_budget` を
Ollama の `options.num_ctx` として渡し、`num_predict` も渡します。また、モデルを 10 分間ロードした
ままにし、設定した host に API route を追加します。`commandagent --doctor` には context budget と
一致する Ollama の `num_ctx` が表示されます。最初の provider turn でモデルをロードした後、
`ollama ps` の `CONTEXT` 列にも同じ値が表示されます。

### Ollama thinking

`--think` を指定すると、解決後の provider が Ollama であるすべての役割について、Ollama
リクエストのトップレベル `think` フィールドを送信します。単独指定は boolean `true` を送り、
明示値には曖昧さのない等号形式を使います。

```bash
commandagent --provider ollama --model qwen3 --think
commandagent --provider ollama --model gpt-oss:20b --think=high
commandagent --provider ollama --model qwen3 --think=false
```

受け付ける値は `true`、`false`、`low`、`medium`、`high` です。GPT-OSS などでは boolean
ではなくレベル指定が必要です。CommandAgent はモデルの対応可否を推測せず、値の受理または
拒否は Ollama に委ねます。executor と planner のどちらも Ollama でない場合、`--think` は
エラーになります。

Ollama が `message.thinking` に分離して返す思考本文は、TUI、assistant content、会話履歴、
イベントのいずれにも含めません。最終的な `message.content` と tool call だけを既存の応答経路で
処理します。モデル固有の動作は Ollama 公式の
[thinking ドキュメント](https://docs.ollama.com/capabilities/thinking)を参照してください。

### ローカルセットアップ

```bash
ollama serve
ollama pull <model-id>
curl http://localhost:11434/api/tags
commandagent --provider ollama --model <model-id>
```

`/api/tags` に tag を含む正確な model ID が表示されることを確認してください。公式の
[Ollama API introduction](https://docs.ollama.com/api/introduction) と
[モデル一覧 endpoint](https://docs.ollama.com/api/tags)も参照してください。

### リモートまたは既定値以外のホスト

Ollama process でサーバーの bind address を設定し、CommandAgent に到達可能な base URL を
指定します。

```bash
OLLAMA_HOST=0.0.0.0:11434 ollama serve
commandagent --ollama-host http://server.example:11434 \
  --provider ollama --model <model-id>
```

`OLLAMA_HOST` は Ollama サーバーを設定し、CommandAgent 自体は `--ollama-host` を読みます。
CommandAgent が `/api/chat` と `/api/tags` を追加するため、フラグ値に `/api` を含めないでください。
localhost の外へ Ollama を公開するとネットワーク上のセキュリティに影響します。公式の
[Ollama サーバー設定](https://docs.ollama.com/faq)に従い、アクセスを制限してください。

## 秘密情報の取り扱いチェックリスト

- クラウドのキーと token は `~/.commandagent/credentials.env`（mode `600`、ディレクトリ
  `700`）または起動プロセスの環境だけに保存します。Gemini は当面 workspace `.env` も利用
  できます。キーを `config.toml`、preset、suite、ゴール、コマンド引数には保存しません。
- LM Studio token はサーバー認証を有効にした場合だけ、同じ認証情報源へ保存します。
- Unix permission が使える環境では credentials store と一時的な workspace `.env` を `600` に
  設定し、store に symlink を使いません。
- `~/.commandagent/credentials.env` を編集したら CommandAgent（REPL と GUI サーバーを含む）を
  起動し直します。
- キー値を画面表示、screenshot、issue への貼り付け、端末 transcript の採取対象にしません。
- 認証情報のファイルを version control から除外し、commit 前に stage 済みファイルを確認します。
- プロバイダが対応する場合は用途別の最小権限キーを使い、露出が疑われたら直ちに rotate します。
- Ollama host をサービス endpoint として扱い、認証のないローカルサーバーを信頼できない
  ネットワークへ公開しません。
- LM StudioでServe on Local Networkを有効にする場合も同じ制限を適用します。
- workspace `.env` の値を使う時は、資格情報らしい名前を付けて、まるごとだけでなく断片でも伏せられるようにします。
- 登録した資格情報の値は、まるごとと 16 字以上の連続した断片で伏せます（URL では userinfo・query・不規則な鍵の区切り）。普通の値（`host:port`・path・model 名）は値まるごとだけ伏せ、8 字未満は登録されないため、短い秘密を伏せ字に頼りません。
- コマンド文の検査は渡された文を見るだけで sandbox ではありません。OS レベルの隔離には `--sandbox required` を使います。
