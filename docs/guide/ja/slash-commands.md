# スラッシュコマンド

[English](../en/slash-commands.md) | [ガイド目次](../README.md)

対話型の `commandagent>` プロンプトでスラッシュコマンドを入力します。`/help` は dispatch と
同じコマンドレジストリから描画されるため、インストール済みバイナリの実行時の正となります。

## コマンド一覧

一般コマンドレジストリには主コマンドが 23 件あります。`/quit` は `/exit` の別名として独立して
受け付けるコマンド名なので、受け付ける名前は合計 24 件です。さらに `/directive` と
`/confirm-directive` の 2 名はこのレジストリの外で処理されます。後述の Gate 3/4 専用コマンドの
節を参照してください。

| コマンド名 | `/help` に表示される使用法 | 動作 |
| --- | --- | --- |
| `/help` | `/help [command]` | グループ化したコマンドを表示するか、1 コマンドの詳しい使用法と例を表示します。 |
| `/confirm` | `/confirm <hash>` | 確認した Gate 1 カードを保存し、その依頼を直ちに実行します。strict confirmation が無効なら、8 桁以上の 16 進数を持つ一致した `sha256:` 前方一致も使えます。 |
| `/status` | `/status` | 現在の実行を先に、その後で実効セッション設定と readiness を表示します。 |
| `/model` | `/model <id>` | この REPL セッションで新しい Gate 1 カードに使う executor model を設定します。OpenAI の model ID は起動時と同じ方針で検証します。 |
| `/provider` | `/provider <name>` | この REPL セッションで新しい Gate 1 カードに使う executor provider を設定します。受け付けるのは `ollama`、`lm-studio`、`openai`、`gemini`、`anthropic` の 5 名だけで、汎用 `openai-compatible` はここでは選べません。 |
| `/profile` | `/profile <name>` | この REPL セッションで新しい Gate 1 カードに使う明示 profile を設定します。 |
| `/clear` | `/clear` | 直近の結果を破棄せずに端末画面を消去します。 |
| `/last` | `/last` | 直近の REPL 結果を再表示します。 |
| `/doctor` | `/doctor` | 設定ファイル、プロバイダ readiness、interaction probe、ローカル環境を診断します。設定されたプロバイダによっては、そのホストへ到達確認を行います（例: OpenAI の /v1/models または Responses、Ollama、LM Studio）。API キーがない確認は試行しません。 |
| `/packs` | `/packs` | 実効 profile と intent に対し、`commandagent --packs` と同じ列・順序で compatible な admitted/local pack を一覧表示します。 |
| `/pack` | `/pack <id@version>` | Gate 4 で compatible な admitted exact-byte pack を選び、新しい Gate 1 カードへ戻ります。 |
| `/runs` | `/runs` | ワークスペースの最近の run と recovery 可否を一覧表示します。 |
| `/resume` | `/resume [run-id\|yaml-path]` | recovery UltraPlan を準備して再開します。REPL では直接実行されず、再開可能な recovery がない場合（または id / ファイルが見つからない場合）は理由つきで `Resume unavailable` を表示し、それ以外は Gate 1 の案内を表示します。 |
| `/plan` | `/plan` | アクティブな plan と現在の activity を表示します。 |
| `/plan-steps` | `/plan-steps <goal>` | step plan を生成・保存し、そのパスを表示します。 |
| `/plan-run` | `/plan-run <goal>` | step plan を生成して実行します。REPL では直接実行されず、`--plan-run` を使います。 |
| `/run-plan` | `/run-plan <path>` | 既存の step plan YAML ファイルを実行します。REPL では直接実行されず、`--run-plan` を使います。 |
| `/ultra-plan` | `/ultra-plan <goal>` | UltraPlan を生成・保存し、そのパスを表示します。 |
| `/ultra-plan-run` | `/ultra-plan-run <goal>` | UltraPlan を生成して実行します。REPL では直接実行されず、`--ultra-plan-run` を使います。 |
| `/run-ultra-plan` | `/run-ultra-plan <path>` | 既存の UltraPlan YAML ファイルを実行します。REPL では直接実行されず、`--run-ultra-plan` を使います。 |
| `/setup-interaction-probe` | `/setup-interaction-probe` | 管理対象の Playwright interaction readiness probe をインストールまたは検証します。 |
| `/model-probe` | `/model-probe` | 限定的なモデル動作プローブ一式を実行します。[モデル動作プローブ](model-probe.md)も参照してください。 |
| `/exit` | `/exit or /quit` | TUI を終了します。 |
| `/quit` | `/exit or /quit` | `/exit` の別名として TUI を終了します。 |

未知のスラッシュコマンドは入力エラーとして扱われ、候補がある場合は最も近いコマンドを案内します。
タスクの開始や run summary の生成は行いません。

スラッシュなしの平文は Gate 1 カードを作りますが、まだ実行しません。カードを確認し、表示された
hash または許可された前方一致で `/confirm <hash>` を入力すると実行が始まります。
`/plan-run`、`/run-plan`、`/ultra-plan-run`、`/run-ultra-plan`、`/resume` を REPL で直接入力しても
実行されません。`/resume` は再開可能な recovery がない場合（または id / ファイルが見つからない
場合）は理由つきで `Resume unavailable` を表示し、それ以外は Gate 1 の案内を表示します。ほかの
4 コマンドも Gate 1 の案内を表示します。新しい依頼を実行するには平文で依頼し、Gate 1 カードを
`/confirm <hash>` で確認してください。平文の依頼は新しい run を開始し、plan や recovery を継続
しません。plan ファイルを実行するには `--run-plan` または `--run-ultra-plan` を使ってください。
`/confirm` で始まる run は `/ultra-plan-run` として実行され、実効 profile が `nextjs` のとき
Next.js の使用中ポートと interaction-probe preflight を実行します。各実行コマンドに対応する
ヘッドレス flag は 1 つです: `/plan-run` -> `--plan-run`、`/run-plan` -> `--run-plan`、
`/ultra-plan-run` -> `--ultra-plan-run`、`/run-ultra-plan` -> `--run-ultra-plan`。preflight は
`--plan-run` と `--ultra-plan-run` だけが実行し、`--run-plan` と `--run-ultra-plan` は実行しません。
GUI は初回 run を `--ultra-plan-run`、継続・recovery を `--run-ultra-plan` で開始し、ユーザー
選択の YAML は開きません。preflight は GUI の初回 run（`--ultra-plan-run`）だけが実行し、
継続・recovery（`--run-ultra-plan`）は実行しません。plan コマンドの失敗は REPL を終了せずに
報告されます。

ルート分類器の応答が空で出力上限により途中で切れた場合、REPL は上限を広げてあと1回だけ
確認します（最大 20 秒）。再確認で使える空でない応答が返る間は、同じ REPL セッションの
後続の依頼でも再確認を行います。再確認が空の応答（出力上限で切れた空の応答を含む）を
返した場合は、無駄な待機を繰り返さないよう、そのセッションの残りでは後続の依頼で再確認を
停止します。再確認がタイムアウトした場合は、セッション内で2回目のタイムアウトまでは
後続の再確認を続け、2回目で停止します。出力上限で切れていない空の初回応答は再確認しません。

`/plan` もほかの TUI 表示と同じ端末 glyph の規則に従います。locale は `LC_ALL`、次に `LANG`
から決まります。UTF-8 の locale では plan カードと現在の activity に `✓`、`▶`、`○`、`→`、
`·` を表示し、`LC_ALL=C` などの ASCII の locale ではこれらの表示用 glyph を `ok`、`>`、
`o`、`->`、`|` に置き換えます。そのため ASCII 端末にこれらの glyph は送出しません。
バナー、footer、activity 行と同じ規則です。

完全 hash は常に受け付けます。既定では、8〜63 桁の小文字 16 進数を持つ canonical な
`sha256:` 前方一致を、最新の確認待ち Gate 1 カードに一致する場合だけ受け付けます。
`COMMANDAGENT_STRICT_CONFIRM=1` で完全 hash 一致へ戻せます。保存と event 出力には前方一致では
なく、固定済みの完全 hash を使います。

`/provider` が切り替えられるのは組み込みの 5 名（`ollama`、`lm-studio`、`openai`、`gemini`、`anthropic`）
だけです。汎用 `openai-compatible` は base URL やキー変数を含めて起動前に
`--provider`、`--base-url`、`--api-key-env` フラグまたは preset で設定します。変更する場合は
`/provider` を使わず、設定を見直して CommandAgent を再起動してください。

## Gate 3/4 専用コマンド

`/directive` と `/confirm-directive` は一般コマンドレジストリの外で処理されます。そのため
`/help`、`/help <command>`、上記のコマンド表には表示されません。確認済みの terminal run が
Gate 3 または Gate 4 に達した後だけ利用でき、それ以外のときは REPL が拒否します。

- `/directive <instruction>` は、現在の Gate 3 または Gate 4 の terminal run に対して
  限定された human directive を提案します。REPL は directive hash とともに提案を表示し、
  確認するよう案内します。
- `/confirm-directive <hash>` は、確認待ちの提案を完全で正確な hash で確認し、継続を準備します。

表示された directive hash の完全一致が必要です。上記の Gate 1 の `sha256:` 前方一致は
directive には適用されず、この確認より前に directive が dispatch されることもありません。

## インラインフラグ

スラッシュ入力では、残りの単語をゴールに結合する前に次の上書きを認識します。

| インラインフラグ | 値 | 効果 |
| --- | --- | --- |
| `--profile <PROFILE>` | profile 名 | このコマンドの設定済み profile を上書きし、自動 profile 推論を無効にします。 |
| `--style <STYLE>` | style 名 | このコマンドの設定済み style を上書きします。 |
| `--prompt-layout <stable\|legacy>` | `stable` または `legacy` | このコマンドのプロンプトセクション順序を上書きします。 |

plan を実行または生成するコマンドで有用です。すべてのスラッシュ入力で構文解析されますが、
`/help` や `/status` などの discovery コマンドは適用前に返ります。

```text
/plan-run --profile nextjs --style compact "3011ポートでアプリを作成する"
/ultra-plan-run --prompt-layout stable 現在のプロジェクトを改善する
```

上記の例を REPL で直接入力すると Gate 1 の案内のみを表示します。実行するには平文で依頼し、Gate 1 カードを `/confirm <hash>` で確認してください（ヘッドレス: `--plan-run` と `--ultra-plan-run`）。

## Gate 1 の pack 選択

平文の依頼へ `--pack <id@version>` を付けると、compatible な admitted pack を
Gate 1 で固定します。カードには selector、exact-byte `sha256:` hash、検証箇所、
供給元、byte 検証状態が表示されます。確認後はその完全一致 selection が run に
導入され、event stream に `pack_injected` が記録されます。

```text
Python CLI の絞り込みを作る --pack cli-assist@1.1.0
```

候補は `/packs` で一覧できます。non-full run 後に `pack_change` が available なら、
`/pack <id@version>` で実行します。新しい Gate 1 カードが出て、新しい
`/confirm <hash>` まで dispatch されません。

`--pack <id@version>` を付けて起動した REPL は、終わるまでその pack を保ちます。
その REPL で Gate 1 の `--pack` か Gate 4 の `/pack` が、exact-byte hash まで同じ
pack を指すときは、導入し直さずにそのまま dispatch します。違う pack、または
同じ `id@version` で bytes が違う pack を指すときは、provider を呼ぶ前に理由つきで
拒否します。そのようなカードの確認も拒否します。そのような pack の run への
`/directive` も、提案を作る前に同じく拒否します。提案は作られず、run は元の
Gate 3 または Gate 4 のままです。その pack を使うには、`--pack` を付けずに REPL を
起動し直してください。

REPL は、Gate 1 と Gate 4 のカードの pack を、CLI の `--pack` と同じ根と順序で読みます。
まず `--extension-root`（その直下の `<id>/<version>` と `packs/<id>/<version>` の両方）、
次に workspace の `packs/<id>/<version>` です。したがって `--pack` で extension root から
保持した pack は、その根からカードに表示・dispatch され、供給元は `local`
（`admitted` にはなりません）のままです。`/packs` も同じ根で各 selector を解決するので、
一覧は実際にカードから選べる bytes を指します。複数の根が同じ selector を持つ場合、
一覧には 1 件だけ出て、selection が報告する供給元を添えます。

根が選択した pack を読めないとき、またはその profile / intent が route と合わないときは、
理由つきで拒否します（理由に pack の内容は含めません）。別の根の同名 pack に切り替えず、
入力を続けられます。`--pack` 付きで起動した REPL は、selector を書かない Gate 1 の依頼に
その pack を固定します。route がその pack を使えない場合は、REPL を終わらせずに
理由つきで依頼を拒否します。

## ゴールのテキストと引用符

パーサーはダブルクォート内を除いて空白とタブで分割し、ダブルクォートの区切り文字を削除して、
残った単語を 1 個の空白で結合します。シングルクォートとシェルのエスケープ構文に特別な意味は
ありません。これは小さなコマンドパーサーであり、シェルではありません。

アクションコマンドでは、インラインフラグをゴールの単語より前または途中に置けます。後続値がない
フラグトークンは上書きとして扱われず、ゴールに残ります。語句のまとまりを明確に保ちたい場合は
ダブルクォートで囲んでください。

## 複数行入力

待機中の `commandagent>` プロンプトでは、行末を `\` にするか、ダブルクォートを閉じずに Enter を
押すと入力を継続できます。エディターは継続プロンプト `... ` を表示し、次の行を待ちます。
すべてのダブルクォートを閉じ、現在行の末尾が `\` でない状態で Enter を押すとコマンドを送信します。

```text
commandagent> /ultra-plan-run Build a dashboard \
... with accessible navigation
commandagent> /plan-run "Create a CLI that
... validates configuration"
```

上記の例を REPL で直接入力すると Gate 1 の案内のみを表示します。実行するには平文で依頼し、Gate 1 カードを `/confirm <hash>` で確認してください（ヘッドレス: `--plan-run` と `--ultra-plan-run`）。

既存の単語パーサーへ渡す前に、エディターは継続用の末尾 `\` を削除し、各行を 1 個の空白で
結合します。そのため、継続用バックスラッシュと改行は送信されるコマンドに含まれません。
これはエディターの継続入力であり、シェルのエスケープではありません。

## `$(cat <path>)` 展開

インラインフラグの構文解析後、ゴール内のリテラルな `$(cat <path>)` 形式を、参照先ファイルの
UTF-8 内容で繰り返し置換します。パスはワークスペースの path guard で解決されます。相対パスは
アクティブなワークスペースを起点とし、外へ脱出するパスは拒否されます。これは内部展開であり、
シェルを起動せず、ほかのコマンド置換もサポートしません。

```text
/plan-steps --profile nextjs "$(cat prompts/site-goal.txt)"
```

複数の形式は左から順に展開されます。開始文字列 `$(cat ` に閉じる `)` がなければ、通常の
ゴールテキストとして残ります。ファイルがない、許可されない、UTF-8 でない場合はスラッシュ
コマンドが失敗します。

## プロファイル推論

CLI と選択した preset のどちらでも profile を明示していない場合、各スラッシュコマンドは展開後の
ゴールとワークスペースから profile を推論できます。

1. Next.js のゴールトークンがあれば `nextjs` を選びます。
2. それ以外で Python CLI のゴールトークンがあれば `python-cli` を選びます。
3. それ以外で `package.json` の dependency または devDependency に `next` があれば
   `nextjs` を選びます。
4. それ以外で `pyproject.toml` があれば `python-cli` を選びます。
5. それ以外は設定済み fallback（通常は `generic`）を維持します。

ゴールの根拠はワークスペースの根拠より優先されます。インライン `--profile`、CLI `--profile`、
preset の `profile` のいずれかがあれば、明示値が `generic` でも推論を無効にします。
この処理は `data` profile を推論しないため、明示的に選択する必要があります。

## Gate 1 の必須チェック

Gate 1 カードと実行 verdict は、同じ profile 単位の必須チェック決定を読みます。
Next.js create では既定で `build`、`browser_route`、`interaction_state`、
`T1_testimony` を一覧表示します。クイズ、電卓、カウンター、ダッシュボードなどの
単語を含まない依頼でも、ブラウザ経路と操作状態のチェックは必要です。
モデルが書いた plan のテキストで必須チェックを減らすことはありません。

`interaction_state` を省略できるのは、依頼全体が最終的な閉じた静的形のいずれかと
完全一致する場合だけです。英語は
`[Create|Build|Make] [a|an|the] [Next.js|nextjs] static (page|site|website)`、
日本語は
`[Next.js で|Next.jsで] 静的な(ページ|サイト)を(作って|作成して)(ください)`で、
末尾に `.`/`!` または `。`/`!` を最大 1 文字だけ付けられます。後ろに節や語が続く場合、
否定、`about [...] page` の依頼、推論された capability がある場合は
`interaction_state` を残します。この形の一覧は最終版で、増やしません。

静的形で interaction を省略する場合、カードには理由を英語／日本語で表示し、
`full` の意味にも interaction は不要と表示します。画面は実ブラウザで開き、操作要素の
ない単純な画面なら `browser_route` だけで合格します。開いた画面に操作要素があれば
`partial` のまま `required_check_not_run:interaction_state` を名指しします。
Playwright や画面の証跡がない場合も `partial` で
`required_check_not_run:browser_route` と `/setup-interaction-probe` の案内を表示します。

カードと verdict は同じ契約要件の表を使います。設定された契約（flag が先、次に環境変数）の
capability または evidence が旧 interaction 要件名を含む場合は `interaction_state` を追加し、
読めない契約はカードで `interaction_state` を残します。verdict は bound 契約を使い、
同じ契約に対してカードより多くのチェックを要求しても少なくはしません。カードにない
チェックを追加した場合、結果シートは `check added by the contract's requirements`
（日本語: `契約の求めで増えた確かめ`）を表示します。直接の `/plan-run` にはカードがなく、
この行は表示しません。

`/plan-run` は最終検証の最後に、profile の必須チェック表に `build` がある場合だけ
本番ビルドをもう一度実行します。step のビルドは数えません。追加のビルドには最大約2分
かかることがあります（`DEFAULT_VERIFY_TIMEOUT` 120 秒）。失敗・中断・タイムアウトした
ビルドは run を失敗にします。依存不足・blocked・policy rejected のビルドは run を
`partial` のまま `required_check_not_run:build` にします。`/plan-run` では、実行された
ビルドが依存不足（例: `Module not found`）で失敗した場合も not-run
（`required_check_not_run:build`）の `partial` として報告され、`full` にはなりません。

既知の制限:

- model が command の実行や build の中で、作業場所の node_modules に偽の Playwright を置いた場合は、見分けられない。普通の使い方では、まれです。作業場所の外に入れた Playwright も、作業場所の後に探します。（#1625）
- 契約の file で `browser_interaction` を求めた Next.js の実行（依頼から始めた ultra の実行、headless の `--ultra-plan-run`、回復の計画）は、画面の確かめに合格しても incomplete になり、最終の修理が上限まで走ります（#1626）。契約の file を渡さない普通の実行では起きません。以前は、作業フォルダに残った確かめの記録を読んで合格になる事がありましたが、その記録は判定に使わなくなりました。step plan（headless の `--plan-run`）でこの契約を使うと、最終の判定の前に step の契約の確かめで止まります（以前と同じ）。

## TUI の注意点

- `/model`、`/provider`、`/profile` は現在の REPL process 内だけで維持され、新しい Gate 1
  カードに適用されます。既存カードの固定済み pin は変わりません。
- 履歴は state directory 配下にあるアクティブ workspace 専用の hash leaf だけを読み込みます。
  以前の共有 `history.txt` は保持しますが読み込みません。
- コマンド実行中に Enter を押した入力は、最大 10 行、各行最大 4096 バイトまでキューに入ります。
  Backspace で保留中の入力を編集できます。
- Ctrl-C は interrupt します。Esc は空でない保留入力を消去し、それ以外では interrupt します。
  interrupt を繰り返すと強制 finalize します。
- `/resume` は再開可能な recovery がない場合（または id / ファイルが見つからない場合）は
  理由つきで `Resume unavailable` を表示し、それ以外は Gate 1 の案内を表示します。
- `/exit` と `/quit` は、trim 後の入力全体と一致した場合だけ終了コマンドとして認識されます。
