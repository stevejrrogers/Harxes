# Harxes — SPEC

CLI coding agent viết bằng Rust, chạy trong terminal (TUI) và desktop (egui).
Mục tiêu: **xịn hơn Claude Code** ở những chỗ Claude Code bị trói — provider,
chi phí token, replay phiên — và **ngang Claude Code** ở trải nghiệm tương tác.

Tài liệu này là nguồn sự thật cho mọi phase. Khi code và SPEC lệch nhau, sửa
SPEC trước rồi mới sửa code. `docs/HARXES-PLAN.md` và `docs/ROADMAP.md` là
lịch sử; SPEC này thay thế chúng khi mâu thuẫn.

---

## 1. Định vị và phạm vi

### 1.1 Điểm bán hàng (phải hơn Claude Code)
- **Provider-agnostic:** Anthropic, OpenAI, GitHub Copilot, LiteLLM proxy —
  một config đổi được, không khoá vendor. Claude Code chỉ chạy Claude.
- **Token manager:** đếm và hiện chi phí realtime theo provider-pricing, ngân
  sách trần mỗi phiên, cảnh báo trước khi vượt. Claude Code chỉ có `/cost` thô.
- **Session replay:** ghi mọi lượt (prompt, tool call, kết quả, usage) thành
  file replay; xem lại từng bước, fork từ giữa phiên. Claude Code chỉ resume.
- **Hai UI một lõi:** TUI ratatui + desktop egui dùng chung `app` usecase.
  Claude Code không có desktop GUI thuần (chỉ web/Electron wrapper).
- **Nhẹ và nhanh:** binary Rust tĩnh, khởi động < 100 ms, không Node runtime.
- **Guardrails cục bộ:** permission decider nằm trong domain, kiểm soát được
  bằng test; quy tắc an toàn là code, không phải prompt.

### 1.2 Ngang hàng (phải đạt, không cần hơn)
- Tool-calling loop nhiều vòng (shell, đọc/ghi/sửa file, tìm kiếm).
- Diff preview + phê duyệt từng edit trước khi áp.
- Streaming token, markdown render, syntax highlight trong chat.
- Plan mode, todo, compact, undo, resume phiên.
- `AGENTS.md` / project scaffold tự đọc khi vào repo.

### 1.3 Ngoài phạm vi (v1)
- MCP client/server (sau khi tool-loop ổn định — Phase 8).
- Subagent song song (cần loop + permission vững trước).
- Hooks người dùng tự viết (shell hook chạy trước/sau tool).
- Web UI, IDE extension.
- Fine-tune, local model serving (chỉ nói chuyện qua HTTP API; llama.cpp
  server dùng được ngay qua đường OpenAI-compatible của LiteLLM descriptor).

### 1.4 Quyền riêng tư và an toàn
- API key chỉ nằm trong env var hoặc OS keychain qua `SecretsVaultPort`.
  Không bao giờ ghi vào config JSON, log, session file hay replay.
- Session/replay lưu cục bộ `~/.harxes/sessions/`; không telemetry, không
  máy chủ riêng.
- Lệnh shell nguy hiểm (rm -rf, sudo, curl | sh, ghi ngoài workspace) phải
  qua `PermissionDecider`; mặc định hỏi, danh sách deny cứng không hỏi vẫn chặn.
- Edit file ngoài workspace root: luôn hỏi, không có chế độ tự duyệt.

---

## 2. Provider và giao thức

| # | Provider | Giao thức | Streaming | Tool use | Ghi chú |
|---|----------|-----------|-----------|----------|---------|
| 1 | Anthropic | `POST /v1/messages`, SSE | ✅ | ✅ native | nguồn chuẩn cho tool schema |
| 2 | OpenAI | `POST /v1/chat/completions`, SSE | ✅ | ✅ function calling | map `tool_calls` |
| 3 | GitHub Copilot | copilot_sdk (session riêng) | ✅ | ✅ qua SDK | token qua `gh` CLI login |
| 4 | LiteLLM proxy | OpenAI-compatible, base_url tuỳ ý | ✅ | tuỳ model | mở đường cho mọi model khác |

**Chuẩn đã chốt:** registry/descriptor chứa **full endpoint URL**; adapter
dùng thẳng, không tự nối `/v1/...`. Vi phạm = bug.

Khác biệt tool-format giữa provider nằm **trọn trong adapter** (`infra-llm`),
qua `tool_protocol.rs` của domain. `app` và UI không biết provider nào đang chạy.

---

## 3. Kiến trúc: hexagonal qua Cargo workspace

### 3.1 Tầng và quy tắc phụ thuộc

```
cli (TUI + desktop)  ──►  app  ──►  core-domain
infra-llm / infra-shell / infra-fs / infra-auth / infra-session
                     ──►  app, core-domain
```

- Mũi tên là "được phép phụ thuộc". **Không bao giờ ngược lại.**
- `core-domain` không import gì ngoài std + serde + thiserror + async-trait.
  Không tokio, không reqwest, không ratatui.
- `app` chỉ phụ thuộc `core-domain`; định nghĩa usecase + service, nhận port.
- `infra-*` hiện thực port; không import lẫn nhau, không import `cli`.
- `cli` là composition root duy nhất (`compose.rs`): chỗ duy nhất biết danh
  sách adapter thật.
- Kiểm tra tự động: Cargo dependency graph đã chặn phần lớn; thêm test
  `tool/check_layers.rs` (hoặc `cargo deny`/script) quét `Cargo.toml` các crate
  khớp bảng trên — chạy trong CI.

### 3.2 Domain (đã có, giữ sạch)

Port hiện hành: `LlmPort`, `ShellPort`, `FileSystemPort`, `ConfigStorePort`,
`SecretsVaultPort`, `SessionStorePort`, `PermissionDecider`, `ToolObserver`,
`TextDeltaSink`. Value objects: `Message`, `Role`, `ProviderId`, `ModelId`,
`TokenUsage`, `ToolCall`.

Bổ sung cho SPEC này:

```rust
// Ngân sách token mỗi phiên — logic thuần, test không cần LLM.
pub struct TokenBudget {
    pub max_cost_usd: Option<f64>,
    pub max_tokens: Option<u64>,
}
pub enum BudgetVerdict { Ok, Warn(String), Exceeded(String) }
// pure fn: check(usage_so_far, pricing, budget) -> BudgetVerdict

// Replay: mỗi phiên là chuỗi event append-only.
pub enum SessionEvent {
    UserPrompt { text: String, at: Timestamp },
    AssistantDelta { text: String },
    ToolCallStarted { call: ToolCall },
    ToolCallFinished { id: String, result: ToolResultSummary },
    EditProposed { diff: UnifiedDiff },
    EditDecision { approved: bool },
    Usage { usage: TokenUsage, model: ModelId },
}
```

Lỗi domain đã có (`LlmError`, `ShellError`, `FsError`…); mọi lỗi mới là
variant, không phải `anyhow` xuyên tầng.

### 3.3 Application

Usecase trung tâm: `agent_loop` —

```
user_prompt -> llm(tools declared) -> parse tool_use ->
  PermissionDecider hỏi/duyệt -> execute qua port ->
  append tool_result -> llm tiếp ... (LoopLimits: max vòng, max cost)
  dừng khi stop reason text-only hoặc budget Exceeded
```

Service:
- `ProviderRegistry`: descriptor tĩnh + LiteLLM descriptor động từ config.
- `FileEditService`: tạo `UnifiedDiff` trước, áp sau khi có `EditDecision`.
  **Không bao giờ ghi file trước khi duyệt** (trừ chế độ auto do người dùng bật).
- `TokenAccountant` (mới): cộng dồn `TokenUsage` × bảng giá → chi phí; phát
  `BudgetVerdict` cho UI.
- `SessionRecorder` (mới): nhận `SessionEvent`, ghi qua `SessionStorePort`.

### 3.4 Infrastructure
- `infra-llm`: adapter Anthropic/OpenAI (+ SSE chung `sse.rs`), Copilot adapter
  ở `cli/copilot.rs` hiện tại — **di chuyển về infra-llm** khi Phase 2 (nó là
  adapter, không phải UI).
- `infra-shell`: tokio process, stream stdout/stderr realtime, timeout, kill.
- `infra-fs`: workspace-rooted; đường dẫn ngoài root trả lỗi riêng để
  PermissionDecider phân biệt.
- `infra-session`: JSON config + JSONL event log (mỗi dòng một `SessionEvent`
  — append nhanh, replay đọc tuần tự, crash giữa chừng không hỏng file).
- `infra-auth`: env vault + OS keychain (macOS Security.framework trước).

### 3.5 Presentation — TUI là mặt trận chính

Nguyên tắc: **mọi thứ thấy được, mọi thứ huỷ được.** Người dùng luôn biết
agent đang làm gì, tốn bao nhiêu, và Esc luôn dừng được.

Phải đạt (so trực tiếp với Claude Code):

- **Status bar thường trực:** model, provider, context đã dùng (% + tokens),
  chi phí phiên (USD), trạng thái loop (idle / thinking / tool). Claude Code
  giấu context %; Harxes hiện luôn.
- **Diff viewer trong TUI:** edit hiện unified diff có màu (syntect), phím
  `y`/`n`/`a` (duyệt / từ chối / duyệt hết lượt). Chưa duyệt chưa chạm disk.
- **Permission prompt theo loại:** lệnh shell lạ hiện nguyên văn + thư mục
  chạy; chọn "cho phép lần này / phiên này / luôn (ghi config)".
- **Markdown render:** heading, list, bảng, `code` inline; code block có
  syntax highlight + số dòng; copy block bằng phím.
- **`@file` picker:** gõ `@` mở fuzzy finder (tên file trong workspace, tôn
  trọng .gitignore); chọn xong chèn nội dung làm context attachment, hiện chip
  đính kèm trên ô nhập.
- **Tool block gọn, mở được:** mỗi tool call một block gập/mở (Enter), hiện
  1 dòng tóm tắt khi gập; stdout dài stream vào block, không tràn chat.
- **Esc = dừng loop** (huỷ request đang bay, kill process shell con);
  Ctrl+C hai lần = thoát.
- **Multi-line input** (đã có), history ↑/↓, Alt/Shift+Enter xuống dòng.
- Slash commands hiện có giữ nguyên: `/clear /compact /cost /exit /help
  /plan /sessions /theme /todo /undo`; thêm `/replay`, `/budget`, `/provider`,
  `/model`.

Desktop egui: cùng usecase, cùng event stream; không viết lại logic nào —
chỉ render. Tính năng mới vào TUI trước, desktop bám theo sau một phase.

### 3.6 Khi lỗi

| Lỗi | Người dùng thấy |
|-----|-----------------|
| API key thiếu/sai | "Chưa có key cho <provider>" + hướng dẫn env var / `harxes auth` |
| 429 / rate limit | Đếm ngược retry tự động (backoff), nút Esc để huỷ |
| 5xx / timeout | Thử lại tối đa 2 lần, rồi báo + gợi ý đổi provider bằng `/provider` |
| Tool lỗi (shell exit ≠ 0) | Không phải lỗi app: kết quả đưa lại cho model như dữ liệu |
| Budget Exceeded | Loop dừng giữa vòng, báo chi phí, hỏi nâng trần hay dừng |
| Session file hỏng | Đọc được tới dòng JSONL hỏng thì dừng ở đó, báo rõ, không mất cả phiên |

---

## 4. Cách thêm một provider mới

Thêm provider = thêm descriptor + (nếu format mới) adapter. **Không sửa
adapter khác, không sửa UI, không sửa app.**

1. Thêm descriptor vào `provider_registry.rs`: id, **full endpoint URL**,
   env var của key, bảng giá (input/output per 1M tokens), capability flags
   (tool use? streaming?).
2. Format OpenAI-compatible (đa số): xong — adapter OpenAI dùng lại.
3. Format mới: tạo `crates/infra-llm/src/providers/<ten>.rs` — map Message/
   Role/ToolCall hai chiều, parse usage, dùng `sse.rs` cho streaming.
4. Test: vector request/response cố định (ghi từ API thật hoặc docs chính
   thức), map role, parse tool_use, parse usage, lỗi 4xx/5xx.
5. Cập nhật bảng mục 2 của SPEC.

Tiêu chí: `git diff` chỉ chạm registry, thư mục provider mới, test, SPEC.

---

## 5. Phase và tiêu chí hoàn thành

Mọi phase đều phải đạt chung:
- `cargo build` + `cargo clippy --all-targets` không warning.
- `cargo test --workspace` xanh toàn bộ.
- SPEC cập nhật nếu có quyết định mới (ghi vào **Trạng thái** của phase).

### Phase A — Chốt nền đang dở (commit được khối 6000 dòng)
- Tool-loop + SSE + file edit + permission + Copilot hiện tại chạy ổn.
- Dọn: Copilot adapter rời `cli/` về `infra-llm` hoặc ghi rõ lý do ở lại.
- Thêm `tool/check_layers` chạy trong CI (GitHub Actions có sẵn `.github/`).
- **Xong khi:** working tree sạch, commit theo nhóm logic; trên repo thật gõ
  "sửa bug X trong file Y" → agent đọc file, đề xuất edit, duyệt, áp, test xanh.
- **Trạng thái:** xong phần chính.
  - Commit 5 nhóm theo tầng; clippy 0 warning; 68 test xanh; `check_layers.sh`
    + CI GitHub Actions (clippy -D warnings, test, layer check).
  - Gỡ vi phạm tầng: `infra-llm` không còn phụ thuộc `infra-auth` (dep thừa).
  - Copilot chạy thật: SDK mặc định đòi in-process runtime không được compile
    (feature chỉ có `bundled-cli`) → đổi sang `for_spawned_stdio`. E2E trên
    repo thật: đọc file trả lời đúng; tạo file + verify qua tool loop OK.
  - One-shot từng treo vĩnh viễn ở `ApprovalGate` (không ai resolve) → thêm
    approver thread: TTY hỏi y/N, non-TTY từ chối + nhắn, `--yes` cho script.
    Đã test cả chiều approve (file được tạo) và deny (file không tồn tại).
  - `default-run = "harxes-cli"` (trước đó `cargo run` hỏng vì 2 binary).
  - Copilot adapter vẫn ở `cli/copilot.rs`: nó phụ thuộc `ApprovalGate` (hiện
    ở compose) và copilot_sdk tự quản tool loop — dời về infra khi Phase B
    chuẩn hoá gate thành port.

### Phase B — Diff viewer + permission UI trong TUI
- Unified diff màu, `y/n/a`, chưa duyệt chưa ghi disk (FileEditService).
- Permission prompt 3 mức (lần này / phiên / luôn), ghi "luôn" vào config.
- Esc huỷ loop: cancel token xuyên agent_loop, kill shell con.
- **Xong khi:** demo trên repo thật — agent đề xuất 3 edit, từ chối 1, file
  bị từ chối không đổi byte nào; Esc giữa stream dừng trong < 500 ms.
- **Trạng thái:** code xong, chờ demo tay trên TUI.
  - Permission 4 phím trả lời trực tiếp (không cần Enter): `y` lần này,
    `s` phiên này (`ApprovalGate::allow_session`), `w` luôn — ghi command word
    vào `allowed_commands` trong config, `n`/Esc từ chối. Phím gõ khi đang có
    prompt không lọt vào ô nhập.
  - "Luôn" theo **command word** (token đầu lệnh shell); edit file không có
    "luôn" — chỉ once/session (chủ đích: mỗi diff phải được nhìn).
  - Diff preview tô màu unified (+xanh/−đỏ/@@ cyan) ngay trong panel.
  - Esc khi đang chạy: abort turn task (shell con chết theo `kill_on_drop`),
    `cancel_all` gate, báo "⏹ cancelled". Esc không còn thoát app nhầm.
  - Test: session-allow bỏ qua gate; allowlist bỏ qua gate còn lệnh khác vẫn
    bị chặn (72 test xanh). E2E one-shot Copilot vẫn chạy.

### Phase C — Markdown + syntax highlight + tool block
- Render markdown trong chat (bảng, list, heading); syntect cho code block.
- Tool block gập/mở, stream stdout realtime vào block.
- Status bar: model, context %, cost, trạng thái loop.
- **Xong khi:** trả lời có bảng + code Rust hiển thị đúng màu theo theme
  sáng/tối; lệnh `cargo test` dài stream từng dòng vào block đang mở.
- **Trạng thái:** xong (kế hoạch chi tiết: `docs/UI-PARITY.md`).
  - Markdown renderer tự viết (`md.rs`): heading, bullet, numbered, quote,
    bảng căn cột, inline code/bold/italic, fence qua syntect — unit test từng
    loại. Dùng chung inline parser (`Seg`) cho cả TUI lẫn desktop.
  - Tool block gập/mở bằng Ctrl+O, mở hiện 30 dòng cuối + marker cắt.
  - Status: gauge ctx % theo cửa sổ model (vàng 60%, đỏ 85%), trạng thái
    idle/thinking/tool, gợi ý /compact theo ctx ≥ 80%.
  - Streaming delta thật vào chat qua `continue_chat_stream` (C4).
  - Desktop (D1–D3 một phần): markdown chat, approval card 4 nút (Deny /
    Once / Session / Always-persist) + diff màu, strip tokens·cost·ctx%,
    Esc = Stop, Cmd+K = phiên mới. Còn thiếu: theme sáng/tối đồng bộ.

### Phase D — Token manager (điểm hơn Claude Code #1)
- Bảng giá per-model trong registry; `TokenAccountant` cộng realtime.
- `/budget 2usd` đặt trần; `BudgetVerdict::Warn` ở 80 %, `Exceeded` dừng loop.
- `/cost` chi tiết: theo lượt, theo tool, theo model; context % trên status bar.
- **Xong khi:** test thuần cho check(usage, pricing, budget); phiên thật vượt
  trần giả (0.01 USD) dừng đúng giữa loop và hỏi.
- **Trạng thái:** xong phần lõi.
  - `budget.rs` trong core-domain: `ModelPricing` theo chiều in/out (bảng giá
    list thật), `usage_cost`, `TokenBudget`, `check_budget` (Warn 80% /
    Exceeded) — 5 test thuần.
  - `LoopLimits.budget`; agent_loop check sau mỗi lượt LLM: Exceeded → dừng
    giữa vòng, `LoopOutcome.stopped_by_budget`; Warn → `budget_warning`.
    Test: loop dừng trước lượt 2 khi vượt trần.
  - CLI: `--budget <usd>`; REPL `/budget 2 | off`; mỗi turn truyền phần còn
    lại (trần − đã tiêu); hết trần thì từ chối gửi và chỉ cách nâng.
  - `/cost` giờ là bảng markdown theo lượt (model, in, out, $) + tổng + trần.
  - Cost tính theo giá in/out thật (`ui::cost_usd`) thay blended ước lượng;
    status panel hiện `$spent / $cap`; desktop dùng cùng hàm.
  - **Giới hạn:** Copilot adapter đi qua SDK riêng, không báo usage → ngoài
    vòng budget. Budget áp cho đường AgentLoop (Anthropic/OpenAI/LiteLLM).

### Phase E — Session replay (điểm hơn Claude Code #2)
- `SessionRecorder` ghi JSONL event; `harxes replay <id>` mở TUI chế độ xem:
  bước tới/lui bằng phím, thấy từng tool call + diff + usage.
- Fork: từ một bước bất kỳ, `f` tạo phiên mới với context tới bước đó.
- `/sessions` liệt kê kèm chi phí tổng từng phiên.
- **Xong khi:** phiên 10 lượt replay đủ 10; fork từ bước 5 chạy tiếp được;
  file replay không chứa API key (test grep).
- **Trạng thái:** xong bản đầu (trên transcript sẵn có thay vì event log riêng
  — đủ cho replay/fork; JSONL event log dời sang khi cần timing chi tiết).
  - `SessionRecord.turn_usage` (model, in, out per lượt, serde default nên
    file cũ vẫn đọc được) — ghi từ REPL và desktop.
  - `harxes --replay <id>`: TUI bước tới/lui (←/→), `f` fork tại bước hiện
    tại → session mới `<id>-fork-<pid>` + lệnh resume in ra, `q` thoát.
  - `/sessions` hiện số message + chi phí thật từng phiên + lệnh resume/replay.
  - Test: `transcript_steps` nhóm đúng user/assistant+tool/final và mốc cắt
    fork; key không nằm trong SessionRecord (chỉ transcript + usage).

### Phase F — `@file` picker + context manager
- `@` mở fuzzy finder (tôn trọng .gitignore); chip đính kèm; `@dir/` đính cây.
- Auto-compact: context chạm 80 % cửa sổ model → tóm tắt lượt cũ (gọi model
  rẻ nếu config có), giữ system + đính kèm + N lượt cuối.
- **Xong khi:** gõ `@src/ma` ra gợi ý đúng; phiên dài qua ngưỡng tự compact,
  usage giảm thấy được trên status bar, agent vẫn nhớ việc đang làm.
- **Trạng thái:** xong.
  - `@` mở fuzzy picker: `git ls-files` (tôn trọng .gitignore, cap 5000),
    fallback walker bỏ `.hidden/target/node_modules`; subsequence match;
    gợi ý thay đúng token `@...` cuối input.
  - Submit: mỗi `@path` tồn tại được đính nội dung (cap 20KB + marker cắt)
    dưới prompt, chip `📎 attached: path` hiện trong chat. File không tồn tại
    bỏ qua im lặng.
  - Auto-compact: trước khi gửi, ctx ≥ 80% cửa sổ model → tự compact (dùng
    chung `compact_transcript` với `/compact`), báo một dòng; lỗi compact
    không chặn lượt chat.
  - Test: fuzzy/at_token, attach file thật + bỏ file thiếu.
  - `@dir/` đính cả cây: chưa làm (ít dùng, chờ nhu cầu).

### Phase G — LiteLLM + đổi provider giữa phiên
- Descriptor động từ `~/.harxes/config.json` (base_url, key env, giá, flags).
- `/provider` và `/model` đổi ngay giữa phiên, lượt sau dùng model mới,
  cost tính theo giá mới.
- **Xong khi:** cùng một phiên chạy lượt 1 Anthropic, lượt 2 qua LiteLLM
  (model local), cost hiển thị đúng hai bảng giá.
- **Trạng thái:** xong phần CLI.
  - LiteLLM = custom provider OpenAI-compatible trong `~/.harxes/config.json`
    (desktop có sẵn form thêm; CLI nhận qua config + `--base_url`).
  - `/provider <id>` đổi giữa phiên: assemble wiring mới (agent, gate,
    decider), transcript giữ nguyên, model đổi theo default provider mới,
    cost per-turn đã tính theo model từng lượt sẵn (Phase D). `/provider`
    trần liệt kê. Wiring chuyển sang RefCell để swap được.
  - Chưa demo 2 provider thật trong 1 phiên (cần key Anthropic/LiteLLM chạy
    cùng lúc) — cấu trúc xong, chờ demo tay.

### Phase H — MCP client + hooks (rời khỏi "ngoài phạm vi")
- MCP stdio client: đọc `~/.harxes/mcp.json`, tool MCP vào chung tool list.
- Hook shell: trước/sau tool, exit ≠ 0 chặn tool (như Claude Code hooks).
- **Xong khi:** nối một MCP server thật (filesystem server chuẩn) và agent
  dùng tool của nó; hook chặn được `rm` trong demo.
- **Trạng thái:** xong phần lõi.
  - Port mới `ToolBackendPort` (specs/owns/call); AgentLoop merge specs và
    dispatch tên `mcp__<server>__<tool>` sang backend.
  - Crate `infra-mcp`: JSON-RPC 2.0 newline-delimited qua stdio (blocking
    std::process — tool call thưa, không cần reactor), handshake initialize →
    notifications/initialized → tools/list, tools/call parse content text +
    isError. Config `.harxes/mcp.json` (project) hoặc `~/.harxes/mcp.json`
    (global): `{"servers":{"fs":{"command":"npx","args":[...]}}}`. Server
    hỏng thì skip kèm cảnh báo, không chặn app.
  - Hooks: `pre_tool_hook`/`post_tool_hook` trong config; pre exit ≠ 0 chặn
    tool, stderr thành tool result (`blocked by pre-tool hook: ...`); chạy
    qua ShellPort với HARXES_TOOL/HARXES_TOOL_ARGS inline env.
  - Test: handshake + tools/list + tools/call với MCP server Python giả lập
    trong test; hook chặn Bash ở app layer; name round-trip; config parse.
  - MCP/hook chỉ áp cho đường AgentLoop (như budget) — Copilot SDK tự quản
    tool riêng.
  - **Cập nhật:** đường Copilot cũng ăn `.harxes/mcp.json` — map sang
    `SessionMcpOptions` của copilot-sdk (`McpServerConfig::Stdio`), runtime
    Copilot tự quản server. E2E thật: Playwright MCP (`npx @playwright/mcp
    --headless`) — mở example.com đọc title; mở Wikipedia, click link sang
    bài Mozilla, trả đúng tiêu đề trang đích. Điều khiển website hoạt động
    trên cả hai đường provider.

### Phase H2 — Vượt Claude Code: subagents + hoàn thiện
- Tool `Agent` (subagent): model tự tách việc độc lập ra agent con — context
  riêng, cùng tool (trừ Agent, depth cap 1), cùng permission gate, chỉ trả
  báo cáo cuối về parent. `max_iterations` 10 cho sub.
- AGENTS.md ingest fallback CLAUDE.md: repo set up cho Claude Code chạy
  được ngay.
- `/resume` không tham số thành picker: 10 phiên gần nhất đánh số + preview
  câu hỏi đầu; `/resume <n>` chọn theo số, `/resume <id>` như cũ.
- **Trạng thái:** xong. Test: subagent chạy và trả report vào transcript
  parent (script LLM 3 lượt); depth guard; search test cập nhật chữ ký
  execute_call (thêm provider/model để sub dùng cùng model). 100 test xanh,
  clippy 0 warning, layer OK, smoke Copilot OK.

### Phase H3 — Vượt tiếp: song song hoá + lệnh tuỳ biến + revert
- Tool calls trong một lượt chạy **song song** (`join_all`, kết quả giữ đúng
  thứ tự call id) — nhiều subagent/Search/Read cùng lúc; Claude Code chạy
  tuần tự trong một lượt.
- **Custom commands**: `.harxes/commands/<name>.md` (project) và
  `~/.harxes/commands/` (global, project thắng khi trùng tên) thành
  `/name <args>`; body là prompt, `$ARGUMENTS` thay bằng phần sau lệnh;
  tự vào autocomplete.
- **/revert**: WorkspaceFileSystem checkpoint trạng thái trước mỗi write
  (`.harxes/undo/*.json`, cap 50); `/revert` khôi phục write gần nhất
  (file bị agent tạo thì xoá). `/undo` cũ (rollback transcript) giữ nguyên.
- **Trạng thái:** xong. Test: undo restore/remove/empty-stack ở infra-fs;
  101 test xanh; clippy 0 warning; layer OK; smoke Copilot OK.

### Phase H4 — Skills + điều khiển thiết bị
- **Skills**: `.harxes/skills/<name>/SKILL.md` (project) + `~/.harxes/skills/`
  (global, project thắng khi trùng tên). Frontmatter `name:`/`description:`;
  danh sách vào system prompt, agent tự đọc SKILL.md khi task khớp — mô hình
  progressive disclosure như Claude Code.
- One-shot mode giờ cũng nhận context block (AGENTS.md, memory, skills) như
  TUI.
- **Điều khiển thiết bị** — chứng minh E2E, không cần code mới:
  - Skill: agent tự đọc skill "greeting" và trả đúng chuỗi quy ước.
  - iOS simulator: mở URL + screenshot qua `xcrun simctl`, trả đúng kích
    thước ảnh (1206×2622).
  - Android emulator: mở URL + screencap qua `adb -s`, trả đúng 1080×2424;
    khi 2 emulator cùng cắm, agent dừng hỏi chọn máy thay vì đoán.
  - UI-control sâu hơn (tap theo element): cắm mobile-mcp qua
    `.harxes/mcp.json` — cùng pipeline MCP đã E2E với Playwright.
- **Trạng thái:** xong. 102 test, clippy 0 warning, layer OK.

### Phase H5 — Hoàn thiện cuối
- `@dir/` đính listing thư mục (đệ quy, bỏ .git/target/node_modules, cap
  200 file) thay vì nội dung.
- Event log JSONL: `~/.harxes/sessions/<id>.events.jsonl` — mỗi lượt một
  dòng `turn` (model, usage) + một dòng `tool` cho mỗi tool call mới
  (preview 120 ký tự). Đường TUI.
- Desktop dark theme: palette light/dark tập trung (`pal()`, flag atomic để
  helper tự theo theme), nút 🌙/☀ trên header, lưu `desktop_theme` vào
  config, egui Visuals đổi theo.
- **Trạng thái:** xong phần code; dark theme cần mắt người duyệt màu.
  102 test, clippy 0 warning, layer OK, smoke Copilot OK.

### Phase I — Đánh giá đối đầu
- Checklist 20 tác vụ thật (sửa bug, thêm feature, refactor, giải thích code)
  chạy song song Harxes vs Claude Code trên cùng repo; ghi `docs/versus.md`:
  thời gian, chi phí, số lần phải can thiệp.
- **Xong khi:** ≥ 15/20 tác vụ Harxes hoàn thành không thua về kết quả; chi
  phí đo được thấp hơn nhờ budget/compact; các mục thua có issue rõ.
- **Trạng thái đợt 2 (khó hơn, fixture Rust xuyên file):** 3/4 PASS —
  crossfile 50s (bug một module lộ qua hai module khác), multistep 73s
  (module mới + re-export + test), errorhandling 102s (đổi chữ ký sang
  Result xuyên crate); apichange lần 1 vấp content-filter 400 của OpenAI,
  reword prompt thì PASS 44s — cộng dồn 12/12.
- **Trạng thái:** đợt 1 xong — 8/8 PASS (fix bug, feature, viết test,
  refactor, giải thích, tạo file mới, tìm kiếm, git commit) qua Copilot
  one-shot, chấm tự động. Chi tiết `docs/versus.md`. Fail hạ tầng duy nhất
  (Copilot wait-timeout 180s) đã sửa thành 600s. Còn lại: mở rộng lên 20
  task + đo chi phí qua provider có usage.

---

## 6. Kiểm thử

- **Domain/app:** unit test thuần với `FakeLlmPort`, `FakeShellPort`,
  `InMemoryConfigStore` — mọi usecase test không cần mạng.
- **Adapter LLM:** vector request/response cố định mỗi provider; test SSE
  parser bằng stream cắt khúc ác ý (chunk giữa `\n\n`, giữa UTF-8).
- **TUI:** test render bằng `ratatui::backend::TestBackend` cho các màn
  chính (diff viewer, permission prompt, status bar).
- **E2E decider gate** (đã có) giữ xanh; thêm E2E "đề xuất edit → từ chối →
  file không đổi".
- **Kiến trúc:** `tool/check_layers` trong CI.
- **Review sau mỗi phase** bằng phiên agent mới: vi phạm tầng, key lọt ra
  file/log, file bị ghi trước khi duyệt.

---

## 7. Rủi ro

| Rủi ro | Giảm thiểu |
|--------|-----------|
| Provider đổi API/giá | Bảng giá trong registry dễ sửa; test vector tách khỏi mạng; LiteLLM làm lớp đệm |
| TUI phình to khó giữ (tui.rs đã 29 K) | Tách widget theo file ở Phase B–C; test TestBackend chặn regression |
| Copilot SDK thay đổi | Adapter cô lập sau port; hỏng thì tắt provider, không hỏng app |
| So sánh "ngang Claude Code" chủ quan | Phase I đo bằng checklist việc thật, có số |
| Một người làm, scope rộng | Mỗi phase ra binary dùng được; thứ tự A→I là thứ tự giá trị, dừng ở đâu cũng có sản phẩm |
| Key lọt vào replay/log | Test grep tự động trong CI (Phase E), SecretsVault là đường duy nhất đọc key |
