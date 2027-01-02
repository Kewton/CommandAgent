# トラブルシューティング

[English](../en/troubleshooting.md) | [ガイド目次](../README.md)

最初に、アクティブなワークスペース、選択した preset、プロバイダの役割、model ID を確認します。
TUI の `/status` は実効設定と readiness、`/runs` は最近の run と recovery 情報を表示します。
runtime evidence は通常 `<workspace>/.commandagent/runs/<run-id>/` に書き込まれます。既存の
`.anvil/` run 入力は移行期間中も読み取り可能です。

## 前回の run 後に REPL が Collecting で始まる

確認済みの run が終わって CommandAgent を終了したあと、次に起動した REPL は通常の Collecting 状態から
始まり、新しい Gate 1 へ進みます。確認が復元されるのは、現在の event stream に一致する
`route_confirmed` カードと、そのあとの Gate 1 実行の `tui_command_stop` があり、
記録の workspace が現在の workspace と一致する場合だけです。
state directory（`--state-dir`、既定は `~/.local/state/commandagent`）配下の
`boundary-confirmations` を移動または掃除する必要はありません。

確認レコードが壊れている場合、起動時に件数と最初のパスだけを 1 行で警告し、レコードには触れずに
Collecting のまま続行します。同じカードを再確認したいときは、壊れたレコードファイルを
`boundary-confirmations` の外へ自分で移動してください。CommandAgent は削除も移動もしません。

## 同じ REPL セッションで run が終わったあとに新しい依頼を出す

full・limited・failed・interrupted のいずれの run が終わったあとも、同じ REPL セッションで
新しいプレーンテキストの依頼を入力すると新しい Gate 1 カードが表示されます。このカードは
それ自体の確認が必要で、前のカードの確認や confirmed-run のツールスコープは引き継がれません。
新しい Gate 1 が始まるまでは、終了した run の `/directive`、`/pack`、`/packs`、recovery
操作は従来どおり使えます。新しいカードを `n` でキャンセルすると、終了した run の操作へ戻ります
（終了した run がない場合は Collecting へ戻ります）。終了した run の証拠、判定、sheet、event
stream は変わりません。同じカードハッシュの 2 回目は、1 回目の sheet を上書きせず run 用の
サフィックス付き名前に書き込みます。

現在の event stream に `route_confirmed` が既にある場合、次の依頼は既定の
`.commandagent/runs/<new id>/events.jsonl` に新しい run event stream を作ります
（`COMMANDAGENT_EVAL_EVENTS` が設定されていても同じです）。回転した Gate 1 カードには確認前に
新しいパスの 1 行通知が表示されます。`UnmeasuredComplete` のあとの 2 回目の依頼も同じように
回転するようになります（以前は古い stream のまま Gate 1 に進んでいました）。run の直後に
入力した `y` や `n` は確認ではなく通常の依頼として扱われます。

既知の制限: `/pack` の run は終了した run と同じ stream を共有するため summary を上書きし、
`/pack` の run が stop を書く前に失敗すると前の stop を読むことがあります。route が拒否された
場合は classifier の event だけが入った run ディレクトリが残り、回転したカードを `n` でキャンセル
した場合も `bash_sandbox_status` と `route_proposed` だけのディレクトリが残ります。`/runs` には
これらが結果なしで表示されます。後から回転した run（および回転後に保護された 1 つ目の run）の
`Changed files` は runner の tool/step event が記録したパスだけになり、Bash や記録されない
外部プロセスによる変更は含まれません。記録がない場合は workspace 全体の git status を使わず
`not recorded`（日本語では未記録）、切り詰められた一覧は `at least N` 相当として表示し、plan・
evidence・run ディレクトリは載りません。単発の REPL、headless、GUI からの委譲は従来どおり
git status の一覧です。終了済み run のファイルを `COMMANDAGENT_EVAL_EVENTS` で開き直すと、起動時に
その run の `run_start` が追記され summary が running に書き換わる既存挙動は制限として残ります
（終了時には開いたままの区間を閉じます）。2 枚目のカードをキャンセルした後の `/directive` や
`/pack` は保護された stream の記録済み一覧を使い、キャンセルした run のディレクトリを加えません。

## `request_already_satisfied`: 依頼の内容が既に folder にあった

`generic` profile の run は、その run が作った・変えた file で判定します。run の前から
folder にあり、変えていない file は数えません。一致する page が既にあるだけで、何も
作っていない run が合格になることはありません。その run の file（recovery では引き継ぎ元の
run の file を含む）だけでは検査を満たさず、ほかの file を含む folder 全体なら満たす場合は
`warning: request_already_satisfied` を表示し、run は失敗で終わります。既存の file の変更を依頼するか、その file を自分で確認してください。

失敗した run が示す recovery plan を `--run-ultra-plan` で実行した場合（REPL で失敗した run の
plan も、この flag で実行します）は、その plan を保存した run が作った・変えた file のうち内容がそのまま残って
いる物も、最初の run の開始時を基準に数えます。plan を書き換えた場合は数えません。folder が
20,000 file か 256 MiB を超える場合と、recovery が新しい plan を保存する前に中断した場合も、
その run の file は引き継ぎません。

複数の file に分かれた app は、まとめて判定します。run の前からあった source file を
run が変えた場合、名前でつながる source file も一緒に数えます。file 名（`app.js`）、
引用符で囲んだ path（`"./TodoForm"`）、`import`・`from`・`use`・`mod`・`include`・
`using`・`require` の行に書かれた名前（拡張子のない名前は同じ拡張子の file）を参照とみなし、どちら向きにも、何段でもたどります。
run が新しく作った file、文書、test からはつながりません。1 MiB を超える file は名前を
読みません。`index.*`・`__init__.py`・`mod.rs` は親 folder の名前でも参照できます。同じ folder の
Kotlin（`.kt`）・Swift（`.swift`）の file は、import がなくてもつながります。

比較のため、run は開始時に folder の内容の digest を取ります。`.env` や `*.pem` などの
資格情報 file は読まず、link はたどらず、`node_modules` や `target` などの生成
directory と log file（`*.log`・`*.jsonl`）は除きます。20,000 file か 256 MiB を超える folder、または digest が取れない
場合は、file tool が書いた file だけを数え、shell command が書いた file は数えません。
Git の repository では、ignore された file は file tool が書いた場合だけ数えます。

## Bash command が `unreadable shell text` として拒否される

CommandAgent は Bash command を実行前に読み、最後まで読めないものは拒否します。
次の大きさを超える command も拒否します。理由は `unreadable shell text`、または
`the command is too long or nests too deeply to be checked` と表示されます。

- heredoc 本文を除いた command が 384 KiB を超える。
- プログラムや shell に渡る heredoc 本文が 128 KiB を超える。本文の中の本文は
  もう一度数えます（`cat` が file へ書くだけの本文は数えません）。
- heredoc の中の heredoc が 128 段を超える。

展開される brace の組が 1 語に 256 を超える場合も拒否します。長い内容は `Write`
ツールか引用符付きの `cat` heredoc で file に書いてから、その file を実行して
ください。heredoc は区切り語の行で必ず閉じてください。

container scope では、`cd` が 128 個を超え、file の削除・移動・権限の変更も
できる command は拒否します（その先の folder は追わないためです）。短い
command に分けてください。

## `GEMINI_API_KEY is not set`

選択したいずれかのプロバイダ役割が Gemini で、プロセス環境とアクティブなワークスペースの
`.env` の両方で `GEMINI_API_KEY` が存在しないか空の場合に出る正確な起動エラーです。

1. [Google AI Studio](https://aistudio.google.com/app/apikey) でキーを取得します。
2. CommandAgent を起動するシェルで `GEMINI_API_KEY` を設定するか、
   `<workspace>/.env` に `GEMINI_API_KEY=<secret>` を置きます。
3. `.env` を使う場合、`--cwd` がそのファイルを含むディレクトリを指すことを確認します。
4. `GOOGLE_API_KEY` は使わないでください。CommandAgent が読むのは `GEMINI_API_KEY` だけです。
5. キーを表示せずに CommandAgent を再起動します。

[プロバイダ認証情報の設定](providers.md#認証情報の設定)も参照してください。OpenAI で対応する
エラーは `OPENAI_API_KEY is not set` です。OpenAI の資格情報は workspace `.env` から読まないため、
起動プロセスの環境に設定します。

## `preflight: port N is busy`

メッセージには実際の数値ポートが入り、`lsof` で特定できれば所有する PID とコマンドも入ります。
次に例を示します。

```text
preflight: port 3011 is busy: pid 1234 (node)
```

### Preflight を実行する理由

この検査は、実効 profile が `nextjs` の generate-and-run アクションだけで実行されます。対象は
CLI または TUI の `plan-run` と `ultra-plan-run` です。ゴールから認識したポートを使い、ゴールに
ポートがなければ `3011` を使います。最初に `127.0.0.1:<port>` への bind を試し、失敗すると
使用中とみなします。`lsof` の検索は情報取得用なので、所有者が `unknown owner` の場合もあります。

### 選択肢と非対話時の動作

対話型端末では次の prompt を表示します。

```text
Choose [k]ill / [a]bort:
```

- `k` または `kill` は Unix で検出した PID に SIGTERM を送り、処理を続けます。PID を検出できなければ
  kill の選択は安全に失敗します。
- それ以外の回答では `preflight aborted: port N is busy` で中止します。
- `--yes` を使うと `--yes never auto-kills processes` で失敗します。
- TTY がない場合（GUI など）は
  `preflight: port N is busy: <owner>; stop the process using port N or use a
  different port, then retry` で失敗します。

既知のサービスを自分で停止または再設定するか、ゴール中の要求ポートを変更する方法を推奨します。
不明な PID を特定せずに終了しないでください。

CommandAgent が実行したコマンドを終了するときは、そのコマンドが作ったプロセスグループを
終了します。そのグループから離れた子孫は追いかけません。これは既知の制限です。

## `preflight: interaction probe unavailable`

同じ Next.js の generate-and-run アクションで、CommandAgent は Playwright が利用可能か検査します。
利用できない場合、理由に続けて次の正確な remediation を表示します。

```text
run /setup-interaction-probe (or commandagent --setup-interaction-probe) to enable interaction release checks
```

動作検証に合格したと装うのではなく、interaction gate を縮退して run を続けます。このため最終 status が
partial になることがあります。ワークスペースから setup コマンドを実行し、Playwright のインストールが
完了してから再試行してください。管理対象ファイルは `.anvil/tools/interaction-probe` に残ります。
明示的な module 探索ディレクトリは `COMMANDAGENT_PLAYWRIGHT_DIR` または旧名の
`ANVIL_PLAYWRIGHT_DIR` で指定できます。

## Next.js の必須ブラウザチェックで partial になる

Next.js create は Gate 1 カードに表示されるチェックを既定で必須にします。
`browser_route`、`interaction_state`、`T1_testimony` などです。必須チェックが
実行されていない run は `full` にならず、`partial` として
`required_check_not_run:browser_route` や
`required_check_not_run:interaction_state`（T1 が実行されていなければ
`required_check_not_run:T1_testimony`）を名指しします。Playwright がない場合は
カードと `/setup-interaction-probe` の案内に従ってください。

カードと verdict から `interaction_state` を省略できるのは、依頼全体が最終的な
閉じた静的形のいずれかと完全一致する場合だけです。カードは省略理由を英語／日本語で
表示し、`full` の意味にも interaction が不要であることを表示します。開いた画面は
共通の操作要素 selector で検査し、操作要素があれば
`required_check_not_run:interaction_state` を名指しして `partial` のままにします。
リンクだけでは数えません。semantic role や列挙された属性がなく click handler だけを
持つ要素は検出できないという制限があります。画面専用の証跡は別ファイル
`browser-screen.json` に保存され、interaction 証跡として読まれることはありません。
静的形で画面証跡がない場合は `partial` となり
`required_check_not_run:browser_route` を名指しします。

recovery では記録された元の intent（`create` または `fix`）を使います。記録が
ないか壊れている場合は `create` を使い、release-gate reasons に
`recovery_original_intent_unavailable:missing` または
`recovery_original_intent_unavailable:invalid_record` を記録します。overlay profile は
base profile の必須チェックを引き継ぎます。

設定された契約の capability または evidence が旧 interaction 要件名を含む場合は、
カードと verdict の両方で `interaction_state` を追加します。読めない契約はカードで
`interaction_state` を残します。verdict は同じ契約に対してカードより多くを要求しても
少なくはしません。カードにないチェックを追加した場合は、結果シートに
`check added by the contract's requirements`（日本語: `契約の求めで増えた確かめ`）を
表示します。直接の `/plan-run` にはカードがなく、この行は表示しません。

`/plan-run` は必須チェック表に `build` がある場合、最終検証の最後に本番ビルドを
もう一度実行します。step のビルドは数えません。追加ビルドには最大約2分かかる場合が
あります（`DEFAULT_VERIFY_TIMEOUT` 120 秒）。失敗・中断・タイムアウトした最終ビルドは
run を失敗にし、依存不足・blocked・policy rejected の最終ビルドは
`required_check_not_run:build` を名指しした `partial` のままになります。

既知の制限:

- model が command の実行や build の中で、作業場所の node_modules に偽の Playwright を置いた場合は、見分けられない。普通の使い方では、まれです。作業場所の外に入れた Playwright も、作業場所の後に探します。（#1625）
- 契約の file で `browser_interaction` を求めた Next.js の実行（依頼から始めた ultra の実行、headless の `--ultra-plan-run`、回復の計画）は、画面の確かめに合格しても incomplete になり、最終の修理が上限まで走ります（#1626）。契約の file を渡さない普通の実行では起きません。以前は、作業フォルダに残った確かめの記録を読んで合格になる事がありましたが、その記録は判定に使わなくなりました。step plan（headless の `--plan-run`）でこの契約を使うと、最終の判定の前に step の契約の確かめで止まります（以前と同じ）。

## フッター描画の問題

固定 footer が出力に重なる、cursor の跡が残る、terminal multiplexer 内で乱れる場合は、今回の
呼び出しで無効にします。

```bash
commandagent --footer off
```

scrollback の breadcrumb は残ります。`--no-footer`、トップレベル／preset の `footer = "off"`、
空でない `COMMANDAGENT_NO_FOOTER` または `ANVIL_NO_FOOTER` も代替手段です。
`NO_COLOR` は color を除きますが footer は無効にしません。異常終了後は、端末を reset または
開き直すと terminal emulator に残った scroll region を消せる場合があります。

## Model ID が存在しない

CommandAgent は通常、プロバイダ横断の catalog を持たず model ID を選択したプロバイダへ渡します。
唯一警備するaliasは組み込み OpenAI の model ID `gpt-5.6` で、executor、planner、classifier の
すべての OpenAI 役割で dispatch 前に拒否します。厳密ID `gpt-5.6-luna`、`gpt-5.6-terra`、
`gpt-5.6-sol`、または利用可能な snapshot 付き Luna/Sol ID を使ってください。この検査は
組み込み OpenAI provider だけに適用され、model ID をそのまま転送する汎用 `openai-compatible`
transport には適用しません。REPL では `/model <id>` と `/provider openai` への切替が
executor の検査を再実行します。それ以外の存在しない、利用できない、権限がない model は
プロバイダ呼び出し時に失敗します。

### 失敗の見え方

- Gemini は `Gemini streamGenerateContent API failed: <status>` または
  `Gemini interactions API failed: <status>` を表示します。
- OpenAI は `OpenAI request failed: HTTP <status>` を表示します。LunaはChat Completions、
  既存モデルはResponses endpointを維持します。
- Ollama は設定済み再試行後に `Ollama /api/chat failed: <status>` を表示します。
- TUI コマンドは error/failure block を表示して REPL に戻り、直接 CLI アクションは
  `error: ...` とともに非ゼロで終了します。

クラウドプロバイダの `provider_error` event には HTTP status と、run の `events.jsonl` 内に限定長の
response body snippet が入ります。端末エラー自体は意図的に短くなっています。正確な status code と
プロバイダの文言は変わる場合があります。

### 復旧

1. `/status` で実行と planner の両方が意図したプロバイダになっていることを確認します。
2. そのプロバイダの現在の model 一覧から利用可能な model ID をコピーします。ID はプロバイダ固有で、
   version や tag を含む場合があります。
3. Ollama では `ollama list` または `<ollama-host>/api/tags` を確認し、必要なら
   `ollama pull <model-id>` を実行します。
4. `--model` と、それとは別の `--planner-model`、または対応する preset フィールドを修正します。
5. ID が存在しても access denied なら、プロバイダ側の account/project、キー権限、billing、region、
   model availability を確認します。

決定的な無効 model エラーを隠すために検証を弱めたり、再試行回数を増やしたりしないでください。

## Ollama が起動していない

Ollama サーバーが停止または到達不能の場合、通常は最初の試行と設定済み再試行後の request/connect
error になり、connection refused など OS の文言を含むことがあります。設定 host を直接診断します。

```bash
curl http://localhost:11434/api/tags
ollama serve
```

Ollama がすでに application または service で管理されている場合、2 台目のサーバーを起動せず、
その manager から起動または再起動してください。その後、次を確認します。

- `--ollama-host` が CommandAgent を実行する環境から到達可能である。
- 値が `/api` を含まない base URL である。
- container から host への通信では container から見えるアドレスを使っている。
- firewall または proxy が接続を許可している。
- `/api/tags` に実行と planner の正確な model ID が表示される。

[Ollama のホストとモデル](providers.md#ollama-のホストとモデル)も参照してください。listen していない
サーバーは `--chat-timeout-secs` を増やしても直りません。
