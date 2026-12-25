# Harxes — Long-term Roadmap

Mục tiêu: biến `harxes` từ skeleton thành CLI coding agent xịn như Claude Code — workspace-aware,
an toàn, có tool-calling loop và UX terminal tốt.

Kiến trúc: hexagonal (clean) qua Cargo workspace. Mỗi phase kết thúc bằng binary chạy được,
compile sạch; `core-domain` không phụ thuộc infra.

---

## Baseline (24/12/2026, nhánh `desktop-and-terminal`)

Đã có:
- Hai giao diện dùng chung một lõi chat: app desktop (egui) và terminal (ratatui).
- Vòng lặp agent: Bash, Read (đọc theo khúc), Write, Edit, Search, Agent, Todo, Fetch, WebSearch, MCP.
- Bốn chế độ quyền, xem diff trước khi ghi, hoàn tác, tiếp tục/tua lại chat, nén ngữ cảnh, ngân sách.
- Provider: Anthropic, OpenAI và endpoint tương thích, GitHub Copilot.

Còn thua Claude Code:
- Chưa có số đo trên việc thật; mọi so sánh hiện nay là cảm nhận.
- Chưa có plugin, IDE, điều khiển trình duyệt hay máy ảo dựng sẵn.
- Lệnh chạy không có sandbox; chỉ dựa vào hỏi quyền.
- App desktop từng đứng khung hình khi máy quá tải; tin nhắn xếp hàng phải chờ theo.
- Copilot chạy vòng lặp riêng, nên tính năng của lõi không tự có ở đó.

Phase 1–5 bên dưới là kế hoạch ban đầu, phần lớn đã xong. Việc tiếp theo bắt đầu từ Phase 6.

---

## Phase 1 — REPL chạy được + one-shot prompt

Tasks:
1. Adapter LLM Anthropic + OpenAI bằng HTTP client (`reqwest`) trong infra-llm: map roles ↔ provider format; parse content + token usage; timeout.
2. Composition root trong cli/main.rs: vault env → registry → llm adapter → AgentRunner builder.
3. CLI args clap: subcommand mặc định nhận prompt one-shot.
4. Streaming output dạng gõ dần, in token usage cuối lượt.

Demo:
```bash
$ harxes "Giải thích hexagon pattern ngắn gọn"
harxes > [streaming...] Hệ hexagonal...
usage ~= in 500 / out 120 · anthropic/claude-sonnet-4-5
```

Done khi: compile clean, gõ prompt là trả lời streamed.
Dependency mới dự kiến: reqwest + tokio stream sink.

---

## Phase 2 — Tool-calling agent loop

Bước lớn nhất để "giống Claude Code": agent tự quyết định gọi tool nhiều vòng.

Tasks:
1. Domain mở rộng capabilities + message role Tool result; phân loại provider có hỗ trợ tool-use.
2. Registry thành strategy factory động theo capability-profile (format tool call khác nhau Anthropic vs OpenAI).
3. Adapter shell hoàn chỉnh: spawn `/bin/sh -c <cmd>` qua tokio process, stream stdout/stderr realtime, timeout configurable.
4. Adapter filesystem hoàn chỉnh read/write.
5. Usecase agent-loop:

```
user_prompt -> llm(tools declared) -> parse tool_use ->
  execute qua ShellPort/FsPort ->
  append <tool_result> -> llm tiếp ... (max N vòng)
  done khi stop reason text-only
```

6. Guardrails controller: MaxIterations (N=25 default) + total-token cap ở app layer.

Done khi: một task nhiều bước hoàn thành tự động bằng bash/read/write, in step-by-step UI màu/icons ra terminal.

---

## Phase 3 — Workspace awareness & an toàn

Tasks:
1. Permission system: white/black-list paths qua config (`~/.harxes/permissions.*`), confirm với op viết/xoá ngoài allowed list (như `/permission`).
2. Glob/grep helpers tốc độ cao cho SearchFiles/GrepContents.
3. Context/token manager cho cửa sổ ngữ cảnh dài: truncate/summarize các turn cũ khi vượt budget.
4. Session persist/replay transcripts; multi-turn continue khôi phục state sau restart.

Done khi: grep/glob trong repo tốt, không vượt quyền khi chưa confirm, quản lý context trên window lớn, resume session sau thoát app.

---

## Phase 4 — Độ tin cậy & UX pro

Tasks:
1. Retry + backoff cho rate-limit/reset network; resumable mid-turn.
2. Graceful Ctrl-C cancel giữa turn rồi hỏi tiếp tục hay không (không corrupt state).
3. Error categories rõ ràng theo từng lớp nguồn lỗi, hiển thị hữu dụng hơn stack trace thô.
4. TUI renderers giàu hơn: status bar, banner mỗi phase, cost/usage tổng phiên; chuyển sang raw terminal để kiểm soát luồng in.

Done khi: mạng chập chờn không hỏng phiên; cancel sạch sẽ; UI thân thiện với milestone hiển thị progress/cost.

---

## Phase 5 — Native edit/diff & premium feel

Tasks:
1. Edit-tool native (thay những đoạn nhỏ bằng old_string/new_string) + apply diff cục bộ, tự detection số dòng.
2. Diff review bước trước khi agent ghi file quan trọng (`harxes --diff` hoặc confirm hiện golden diff).
3. Mở rộng registry thêm provider khác (e.g. local models qua OpenAI-compatible endpoint).
4. Cân nhắc telemetry/cost report tóm tắt mỗi phiên.

Done khi: sửa file theo từng hunk có review; UX chững chạc như Claude Code.

---

## Phase 6 — Gộp hai lõi

GitHub `main` có 58 commit phát triển riêng từ 09/08. Chuyển từng tính năng, có test, rồi mới ghi nhận merge.

- [x] Fetch và WebSearch, hỏi quyền theo từng trang; không tự theo chuyển hướng sang trang khác.
- [x] Công cụ MCP phải được cho phép trước khi chạy.
- [x] Read theo khúc (`offset`, `limit`).
- [x] Cache prompt của Anthropic, đếm đúng token đã cache.
- [x] Bốn commit của Kyro.PM.BOT: lấy ngắt luồng im 150 giây, giữ câu trả lời nằm trong phần suy luận, báo model khi sắp hết bước. Bỏ phần gửi trích đoạn code theo sự kiện, vì giao diện mới đã hiện diff đầy đủ.
- [x] Glob; gợi ý đoạn gần giống khi Edit không khớp.
- [x] Model dự phòng (trừ Copilot); chờ 429 theo `retry-after`; lỗi 5xx báo sớm.
- [x] Rút gọn kết quả công cụ cũ khi gửi lại.
- [x] Ảnh đầu vào: dán, kéo thả, `@ảnh`, Read đọc ảnh, ảnh từ công cụ MCP.
- [x] Mức suy luận: `/effort` trong terminal, `reasoning_effort` trong config.
- [x] Mức suy luận: nút chọn trong app desktop.
- [ ] Thử mức suy luận, khối suy nghĩ và cache với API thật (cần khóa API).
- [x] Giữ khối suy nghĩ của Claude giữa các bước dùng công cụ.
- [x] Giá theo bảng tháng 12/2026, tính riêng phần đọc và ghi cache.
- [x] Hooks theo tên công cụ, cả với Copilot; mẫu lệnh cho phép và cấm.
- [x] Responses API của OpenAI: Chat Completions không cho gọi công cụ với một
  số model GPT-6.
- [x] Skills theo yêu cầu: bản trong máy đã có sẵn.
- [x] Đưa Fetch và WebSearch sang đường Copilot.
- [ ] Quyết định giữ hay bỏ `harxes-core` (lõi nhúng).

Done khi: mỗi tính năng của `main` được chuyển hoặc ghi lý do bỏ; merge xong; toàn bộ test qua.

---

## Phase 7 — Đo thật với Claude Code

1. (Xong) Bộ 20 việc nhỏ tự dựng trong `bench/`: sửa lỗi, thêm tính năng, refactor, đọc hiểu; mỗi việc có test ẩn và lời giải mẫu. Còn thiếu việc lấy từ repo lớn.
2. Chạy Harxes và Claude Code cùng model, cùng repo, mỗi việc 3 lần. Đã chạy 1 lần (2026-12-25): hoà 17/20, Harxes chậm hơn 5,4 giây mỗi việc.
3. Ghi tỉ lệ đạt, thời gian, token, chi phí, số lần phải hỏi quyền.
4. Sửa từ việc thua nhiều nhất trước.

Done khi: có bảng số trong `docs/versus.md`; tỉ lệ đạt không thấp hơn Claude Code.

---

## Phase 8 — Không bao giờ mất việc

1. Đưa hàng đợi tin nhắn ra khỏi luồng vẽ, để khung hình đứng vẫn chạy tiếp.
2. (Xong) Tắt ngang giữa lượt: mở lại thấy đủ các bước đã xong và nút chạy tiếp. Đã thử `kill -9` ở terminal; bước xong được lưu từ luồng nền, tối đa 0,3 giây một lần.
3. Mở app và terminal dưới 1 giây; Copilot khởi động ngầm. Terminal: khoảng 0,1 giây (lần đầu sau khi build 2,4 giây). App desktop chưa đo.
4. (Xong) Chat 2.000 tin nhắn vẫn cuộn mượt. Terminal phản hồi phím trong 15 ms; desktop cuộn cùng một đoạn tốn 0,2 giây CPU thay vì 1,7.

Done khi: có test tắt tiến trình ở giữa lượt mà không mất bước nào; có số đo cho mục 3 và 4.

---

## Phase 9 — An toàn hơn hỏi quyền

1. Sandbox lệnh trên macOS và Linux: chỉ ghi trong workspace, mạng tắt mặc định. **Đã xong trên macOS**,
   có bộ test thử thoát ra; bản Linux (bubblewrap) đã viết nhưng chưa chạy thử lần nào.
2. Lệnh nằm gọn trong sandbox chạy không cần hỏi; vượt ra mới hỏi. **Đã xong.** Từng tên miền
   cũng hỏi được trên macOS; Linux thì mạng vẫn tắt hẳn.
3. Điểm khôi phục tự động trước mỗi lượt, gồm cả thay đổi do lệnh gây ra. **Đã xong**: `/rewind` ở
   terminal và app desktop, nút "Restore files" ở VS Code.

Done khi: bộ test thử ghi ra ngoài và gọi mạng đều bị chặn; số lần hỏi giảm rõ ở bộ đo Phase 7.

---

## Phase 10 — Điều khiển trình duyệt và thiết bị

1. Trình duyệt: mở trang, đọc, bấm, gõ, chụp màn hình, đọc console.
2. Android qua `adb`; iOS Simulator qua `simctl`.
3. Ảnh chụp hiện ngay trong chat ở app desktop.
4. Quyền theo từng trang và từng thiết bị; không tự nhập mật khẩu hay thanh toán.

Cần có ảnh đầu vào (Phase 6) trước.
Done khi: agent tự sửa một lỗi giao diện web và một lỗi app Android, rồi tự chụp ảnh chứng minh.

---

## Phase 11 — Mở rộng

1. Plugin gồm lệnh, skill, hook, MCP; cài và gỡ bằng một lệnh. **Đã xong**, trừ vài loại hook
   (như `Stop`), language server, và agent khi dùng Copilot.
2. Tiện ích VS Code dùng chung chat với app và terminal. **Đã xong** (`editors/vscode`, qua
   `harxes-cli --acp`; Zed và JetBrains dùng chung cổng này nhưng chưa thử thật). Notebook
   đọc và sửa được theo ô. Còn lại: đưa lên Marketplace.
3. Đọc được `CLAUDE.md`, `.claude/skills`, `.claude/commands` có sẵn để chuyển sang không mất gì.
   **Đã xong**.

Done khi: một repo đang dùng Claude Code mở bằng Harxes chạy được ngay.

---

## Phase 12 — Những thứ Claude Code không tập trung

1. Chọn model theo việc: model rẻ để tìm kiếm, model mạnh để sửa; đổi provider giữa chat.
2. Chạy song song nhiều cách giải trong worktree riêng, tự chấm bằng test, giữ bản tốt nhất.
3. Rẽ nhánh từ bất kỳ bước nào và so hai nhánh cạnh nhau.
4. Chi phí hiện theo từng bước, kèm dự báo trước khi chạy việc lớn.
5. Bắt đầu ở app, làm tiếp ở terminal ngay giữa lượt.

Done khi: từng mục có số đo cho thấy lợi hơn, không chỉ có thêm nút.

---

## Nguyên tắc xuyên suốt

- Mỗi phase ra một milestone có binary chạy được, test đơn vị cho core-domain/app.
- `core-domain` giữ sạch không dependency infra; app phụ thuộc port, infra implement port.
- Tài liệu đi kèm mỗi phase vào `docs/{architecture,guides,patterns}` cho đúng chỗ code comment đang trỏ tới
  (`composition-root.md`, `implement-shell.md`, ...).
- Sau Phase 2 trở đi luôn có guardrails an toàn (iteration cap, token cap). Không bao giờ agent loop không biên độ.
