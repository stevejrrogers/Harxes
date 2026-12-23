# UI Parity Plan — TUI + Desktop ngang Claude Code

Kế hoạch chi tiết cho đêm làm việc. Mỗi mục có tiêu chí "xong khi" đo được.
Thứ tự = thứ tự làm. TUI trước (mặt trận chính), desktop bám theo.
Quy tắc chung: mọi logic mới là pure function test được; TUI/desktop chỉ render.

## Chuẩn so sánh (Claude Code có gì mà mình thiếu)

| # | Tính năng | Claude Code | Harxes hiện tại | Mục |
|---|-----------|-------------|-----------------|-----|
| 1 | Markdown render trong chat | đủ heading/list/bảng/inline | chỉ code fence | C1 |
| 2 | Tool block gọn, mở xem chi tiết | có (ctrl+o verbose) | 1 dòng text trần | C2 |
| 3 | Context % + trạng thái loop | có (auto-compact ngầm) | không | C3 |
| 4 | Streaming delta vào chat | có | typewriter sau khi xong | C4 |
| 5 | Permission 1 phím + diff màu | có | ✅ xong Phase B | — |
| 6 | Esc huỷ turn | có | ✅ xong Phase B | — |
| 7 | @file picker | có | chưa (Phase F) | sau |
| 8 | Desktop GUI | không có | có nhưng thô | D1–D3 |

## C1 — Markdown renderer (TUI)

Pure function `md_lines(text, width) -> Vec<Line>` trong `tui.rs` (hoặc module
`md.rs` mới), thay `agent_lines`:

- [ ] Heading `#`/`##`/`###`: bold + màu (cyan đậm dần nhạt), thêm dòng trống trước.
- [ ] Bullet `- `/`* ` và numbered `1. `: indent 2, dấu `•` màu xám.
- [ ] Inline code `` `x` ``: nền tối hơn + màu vàng nhạt.
- [ ] Bold `**x**`: bold. Italic `*x*`: italic (chỉ khi cả cặp trên 1 dòng).
- [ ] Bảng `| a | b |`: căn cột theo ô rộng nhất, header bold, kẻ `─` dưới header.
- [ ] Code fence giữ nguyên syntect (dùng lại `code_block_lines`), thêm nền khối
      + tiêu đề ngôn ngữ.
- [ ] Blockquote `> `: thanh dọc `▎` màu xám.
- Xong khi: unit test cho từng loại (heading, bullet, inline code, bold, bảng
  2x2, fence rust, quote) — so sánh text content + style spans chính.

## C2 — Tool block gập/mở (TUI)

- [ ] `ChatLine::ToolBlock { summary: String, body: Vec<String> }` thay cho
      Tool khi có chi tiết; `Tool(String)` giữ cho thông báo 1 dòng.
- [ ] Mặc định gập: hiện `⏺ summary` + ` (N dòng — ctrl+o xem)` khi có body.
- [ ] `Ctrl+O` toggle `state.show_tool_detail` (toàn cục, như Claude Code).
- [ ] Mở: body indent 4, màu xám, tối đa 30 dòng cuối + `… (cắt M dòng đầu)`.
- [ ] `run_turn_owned` sinh ToolBlock: summary = tên tool + arg chính
      (`bash: cargo test`, `read: src/main.rs`), body = output.
- Xong khi: test render gập/mở bằng TestBackend hoặc test hàm build lines;
  chạy thật thấy `cargo test` gọn 1 dòng, ctrl+o xem full.

## C3 — Status: context % + trạng thái loop (TUI)

- [ ] Bảng context window theo model (pure fn `context_window(model) -> u64`):
      claude* 200k; gpt-5*/gpt-4o 128k; copilot default 128k; không rõ → 128k.
- [ ] `StatusInfo.context_used` = input tokens của lượt gần nhất (proxy chuẩn
      nhất hiện có). Hiện `ctx 12% ▓▓░░░░░░` + số thô; đổi màu vàng ≥60%, đỏ ≥85%.
- [ ] Trạng thái loop trên status: `● idle` xám / `● thinking` cyan nhấp nháy /
      `● tool: <tên>` vàng (lấy từ active_tools).
- [ ] Gợi ý `/compact` đổi từ đếm message sang ctx ≥ 80%.
- Xong khi: test context_window + % tính đúng; chạy thật thấy % tăng theo hội thoại.

## C4 — Streaming delta vào chat (TUI)

- [ ] Kênh mpsc delta: `run_turn_owned` nhận `Sender<String>`, đẩy từng delta
      (đã có `TextDeltaSink` ở port LLM — nối vào).
- [ ] REPL poll: nhận delta đẩy vào `state.typing_text` (sống), con trỏ ▋ giữ.
- [ ] Hết turn: finalize như hiện tại (ChatLine::Agent). Fallback: provider
      không stream → giữ typewriter cũ.
- Xong khi: chạy Copilot thấy chữ hiện dần theo mạng thật, không đợi xong turn.

## D1 — Desktop: đồng bộ tính năng lõi (egui)

- [ ] Markdown: heading/bullet/inline-code/fence (egui RichText + Frame nền).
- [ ] Tool block collapsible: `egui::CollapsingHeader` mỗi tool call.
- [ ] Permission dialog: modal hiện diff màu (+xanh/−đỏ), nút Once / Session /
      Always / Deny — gọi đúng ApprovalGate như TUI.
- [ ] Status strip: provider, model, ctx %, cost, trạng thái loop.
- Xong khi: build chạy, gửi 1 prompt có code block + 1 edit cần duyệt, thao tác
  đủ 4 nút.

## D2 — Desktop: cancel + session

- [ ] Nút Stop (Esc) huỷ turn như TUI.
- [ ] Danh sách session mở lại được (đã có SessionSummary — nối với store).
- Xong khi: bấm Stop giữa stream dừng < 500ms; mở lại phiên cũ thấy transcript.

## D3 — Desktop: polish

- [ ] Theme sáng/tối đồng bộ `/theme`.
- [ ] Font mono cho code, wrap đúng.
- [ ] Phím tắt: Cmd+Enter gửi, Cmd+K clear.
- Xong khi: checklist thao tác 5 phút không gặp lỗi render.

## Ghi chú thực thi

- Sau mỗi mục: `cargo clippy --all-targets` 0 warning, `cargo test --workspace`
  xanh, commit riêng. SPEC Phase C/D cập nhật Trạng thái khi xong cụm.
- Không phá API port; mọi thứ ở tầng `cli`.
- Thứ tự đêm nay: C1 → C2 → C3 → C4 → D1 → (D2, D3 nếu còn thời gian).
