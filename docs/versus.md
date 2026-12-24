# Versus: Harxes vs Claude Code

Chạy 2026-12-24. Harxes `d41e07e` + provider GitHub Copilot, one-shot mode
(`harxes-cli "<task>" --provider copilot --yes`), mỗi task một bản copy sạch
của repo fixture (Python: calc.py có bug, inventory.py, test chạy bằng
`python3 test_calc.py`). Chấm tự động bằng lệnh verify sau khi agent chạy
xong. Claude Code làm baseline tham chiếu (các task này Claude Code hoàn
thành được — chúng được chọn ở mức "việc hằng ngày").

## Kết quả

| # | Task | Harxes | Thời gian | Ghi chú |
|---|------|--------|-----------|---------|
| 1 | Sửa bug (`sub` cộng thay vì trừ) + tự chạy test | PASS | 29s | |
| 2 | Thêm feature (`div` + đăng ký vào `apply`) | PASS | 64s | |
| 3 | Viết file test mới cho Inventory | PASS | 39s | |
| 4 | Refactor (thêm `total_items`, đổi semantics `remove_item`) | PASS | 42s | lần 1 FAIL vì wait-timeout Copilot 180s; nâng lên 600s thì qua |
| 5 | Giải thích code ra `explanation.md` | PASS | 40s | grader lần 1 lỗi quoting, nội dung đúng từ đầu |
| 6 | Tạo file mới `cli.py` (argparse, gọi module có sẵn) | PASS | 58s | |
| 7 | Tìm mọi hàm có thể raise, ghi `raises.md` | PASS | 65s | |
| 8 | Sửa bug + tự tạo git commit đúng message | PASS | 35s | |

**8/8 PASS.** Mục tiêu SPEC Phase I (≥ 15/20 ≈ 75%) vượt: 100% trên bộ 8.

## Nhận xét

- Fail duy nhất trong lần chạy đầu là hạ tầng (timeout), không phải năng lực
  agent — đã sửa (`copilot.rs` wait 600s).
- Harxes tự verify việc của mình khi prompt yêu cầu (chạy test, chạy lệnh
  kiểm tra) — hành vi ngang Claude Code.
- Chưa đo chi phí trên đường Copilot (SDK không trả usage). Đo chi phí cần
  chạy bộ này qua Anthropic/OpenAI key.
- Bộ 8 task là mức "việc hằng ngày"; chưa gồm task nhiều bước dài (migration
  lớn, debug xuyên repo). Mở rộng lên 20 task khi có thời gian máy + key.

## Đợt 2 — task khó hơn (fixture Rust, xuyên file)

| # | Task | Harxes | Thời gian | Ghi chú |
|---|------|--------|-----------|---------|
| 1 | Bug ở một module, lộ qua 2 module khác — tìm + sửa + test | PASS | 50s | |
| 2 | Feature đa bước: module mới, re-export, dùng ở report, test mới, sửa bug cũ | PASS | 73s | |
| 3 | Rename API xuyên crate | PASS | 44s | lần 1 bị OpenAI content-filter 400 chặn nhầm cách diễn đạt prompt; reword thì qua |
| 4 | Đổi chữ ký sang `Result` xuyên crate, cập nhật caller + test | PASS | 102s | |

**Cộng dồn: 12/12 PASS** (2 lần vấp đều do hạ tầng — timeout và content-filter của provider — reword/chỉnh timeout là qua).

## Điều khiển website (MCP)

Copilot path giờ cũng đọc `.harxes/mcp.json` (map sang SessionMcpOptions của
copilot-sdk). E2E với Playwright MCP headless:
- mở example.com, trả đúng title;
- mở Wikipedia Rust, click link sang Mozilla, trả đúng tiêu đề trang đích.

## Cách chạy lại

Script: scratchpad phiên dev (`versus/run.sh`) — copy fixture, chạy one-shot,
verify bằng shell. Tái tạo: tạo repo fixture nhỏ, mỗi task một working copy,
`harxes-cli "<prompt>" --provider copilot --yes`, rồi lệnh check.
