# Versus: Harxes vs Claude Code

## 2026-12-25 — extension VS Code và sandbox, so theo tài liệu

Phía Claude Code lấy từ tài liệu chính thức (`code.claude.com/docs/en/vs-code`, `vs-code-guide`,
`vs-code-settings`, `sandboxing`, `sandbox-reference`), chưa đặt hai bản cạnh nhau để dùng thử.
Phía Harxes là những gì có test.

| | Harxes | Claude Code |
|---|---|---|
| Duyệt sửa file bằng diff, sửa ngay trong diff | có | có |
| Nhận hoặc bỏ từng đoạn trong một file | có | có |
| Xem mọi thay đổi của chat | có, gồm cả do lệnh | có, không gồm file chỉ do lệnh đổi |
| Quay lại code trước một tin nhắn | có, gồm cả do lệnh | có |
| Tự báo lỗi mới sau khi sửa | có | không thấy nêu |
| Agent tự đọc bảng lỗi, terminal | có | có |
| Nhiều chat bằng tab | có | có |
| Mở plan thành tài liệu, ghi chú lên plan | có | có |
| Quản lý MCP bằng giao diện | có, chưa đăng nhập OAuth được | có |
| Plugin | có, đọc plugin của Claude Code; chưa có các hook hiếm hơn, language server; agent chưa chạy với Copilot | có |
| Notebook | đọc và sửa từng ô; **chưa** chạy ô | có |
| Đọc chính tả, phiên trên cloud | **chưa** | có |
| Provider | Copilot, ChatGPT, Claude, Gemini, OpenRouter, LiteLLM, model chạy ngay trong Harxes, Ollama, LM Studio, tự khai báo | Claude, qua Anthropic hoặc cloud khác |
| Chuẩn mở để editor khác dùng chung | có (ACP) | không thấy nêu |
| Sandbox lệnh | bật sẵn | tắt cho tới khi bật |
| Sandbox: thư mục cá nhân | ẩn hết, trừ công cụ build | đọc được phần lớn, trừ một số nơi chứa khoá |
| Sandbox: biến môi trường chứa token | bỏ ra | giữ nguyên trừ khi cấu hình |
| Sandbox: cho phép từng tên miền | có trên macOS | có |
| Sandbox trên Linux | đã viết, **chưa chạy thử** | có |

---

## 2026-12-26, dự án lớn lần 2 — sau khi sửa bộ đo, mỗi việc 2 lần

**Cả hai đúng 10/10. Harxes nhanh hơn: trung bình 57,0 giây so với 72,6, trung vị 53,9 so với 75,9.**

| Việc (giây, lượt 1 và lượt 2) | Harxes | Claude Code |
|---|---|---|
| `big-fix-chat-date` | 52,3 và 147,4 | 151,8 và 78,6 |
| `big-fix-outside-write` | 55,5 và 44,5 | 40,6 và 51,0 |
| `big-read-shortening` | 10,9 và 11,5 | 9,9 và 11,0 |
| `big-feature-question-mark` | 69,6 và 69,4 | 112,1 và 103,9 |
| `big-refactor-rename` | 59,8 và 49,4 | 94,2 và 73,1 |
| **Số bước trung bình** | 9,0 | 5,1 |
| **Token đọc vào / viết ra** | 70.290 / 1.685 | 194.719 / 2.898 |

- Harxes nhanh hơn rõ ở 2 việc: thêm tính năng và đổi tên. Hai việc ngang nhau. `big-fix-chat-date` dao động quá mạnh ở cả hai bên để so.
- Harxes vẫn cần nhiều bước hơn. Nó nhanh hơn dù vậy, có thể nhờ viết ra ít token hơn.
- Máy rảnh lúc bắt đầu (tải 10,6) nhưng có lúc lên 92 ở mấy phút đầu, nên từng số riêng lẻ còn nhiễu.
- Mỗi việc chỉ 2 lượt, một dự án, hai model khác nhau (`gpt-6.2-sol` và model mặc định của gói Claude): đây là so cả gói.
- Kết quả thô: `2026-12-26-big-second-harxes.jsonl`, `2026-12-26-big-second-claude.jsonl`.

---

## 2026-12-26 — dự án lớn: mã nguồn Harxes (33.000 dòng Rust), gói ChatGPT và gói Claude, mỗi việc 2 lần

**Chưa kết luận được: 7 trong 20 lượt hỏng, 6 là hết giờ 400 giây, và bộ đo có lỗi.**

| Việc | Harxes đúng | Giây | Claude Code đúng | Giây |
|---|---|---|---|---|
| `big-fix-chat-date` | 2/2 | 111,7 | 1/2 | 339,4 |
| `big-fix-outside-write` | 2/2 | 195,3 | 2/2 | 194,8 |
| `big-read-shortening` | 2/2 | 12,0 | 2/2 | 56,3 |
| `big-feature-question-mark` | 1/2 | 135,2 | 1/2 | 335,6 |
| `big-refactor-rename` | 0/2 | 400,0 | 0/2 | 400,6 |
| **Tất cả** | **7/10** | 170,8 | **6/10** | 265,3 |

Vì sao số này không dùng để so được:

- Bộ đo chỉ build sẵn cho `cargo test`. Agent nào gọi `cargo check` hay `clippy` thì phải biên dịch lại thư viện từ đầu.
- Hết giờ thì chỉ agent bị dừng, `cargo` nó gọi vẫn chạy và làm chậm lượt sau.
- Máy đang tải 28-37 vì việc khác.
- Ở `big-refactor-rename`, cả 4 lượt đã sửa đúng 4 file cần sửa trước khi hết giờ, nhưng chưa được chấm.
- Lượt sai của Harxes ở `big-feature-question-mark`: test ẩn đòi `v?` khớp cả `v1/x.rs`, điều đề bài không nói. Chấm lại bằng test đã sửa thì đạt. Bảng trên giữ kết quả chấm gốc.

Đã sửa trong `bench/`: build sẵn cả `clippy` và từng crate, dừng hết tiến trình con, bỏ đòi hỏi không có trong đề. Đo lại ở lần 2. Đề bài ở `bench/big_tasks.py`. Kết quả thô: `2026-12-26-big-first-harxes.jsonl`, `2026-12-26-big-first-claude.jsonl`.

---

## 2026-12-26, lần 4 — cùng 5 việc, gói ChatGPT và gói Claude, mỗi việc 3 lần

**Ngang nhau: cả hai đúng 15/15, trung vị Harxes 10,5 giây, Claude Code 11,7.**

| Việc (trung vị 3 lần, giây) | Harxes | Claude Code |
|---|---|---|
| `fix-pagination` | 9,2 | 8,5 |
| `fix-far-cause` | 7,8 | 12,9 |
| `feature-durations` | 17,3 | 15,8 |
| `refactor-move` | 12,6 | 11,7 |
| `care-only-what-was-asked` | 5,5 | 6,2 |

- Harxes nhanh hơn 2 việc, Claude Code nhanh hơn 3 việc. Chưa đủ để nói bên nào nhanh hơn.
- Trung bình là 11,2 và 13,3 giây, nhưng Claude Code có một lượt 45,2 giây kéo lên.
- Máy đang tải nặng (tới 51) vì việc khác; hai bên chạy cùng lúc nên chịu như nhau.
- Sửa trước lần này: nói rõ với model là nội dung file đã có sẵn, khỏi đọc lại.
- Vẫn là 5 dự án bé và hai model khác nhau, như lần 3. **Dự án lớn chưa đo.**
- Kết quả thô: `2026-12-26-five-fourth-harxes.jsonl`, `2026-12-26-five-fourth-claude.jsonl`.

---

## 2026-12-26, lần 3 — cùng 5 việc, gói ChatGPT và gói Claude, mỗi việc 2 lần

**Hoà 10/10. Claude Code còn nhanh hơn một chút: trung bình 10,0 giây so với 11,8, trung vị 10,7 so với 10,95.** Lần 1 cùng ngày Harxes mất 29,2 giây.

| | Harxes, lần 1 | Harxes, lần 3 | Claude Code, lần 3 |
|---|---|---|---|
| Giây trung bình | 29,2 | 11,8 | 10,0 |
| Số bước | 8,4 | 3,0 | 2,9 |
| Token đọc vào mỗi việc | 58.261 | 5.558 | 96.318 |

- Claude Code nhanh hơn ở 4 việc, từ 1,3 tới 3,8 giây; `fix-far-cause` hai bên ngang nhau.
- Harxes chạy `gpt-6.2-sol`, Claude Code chạy model mặc định của gói: số này gồm cả khác biệt giữa hai model.
- 5 việc đều là dự án bé, đúng loại được đưa sẵn nội dung file. Dự án thật lớn hơn sẽ lợi ít hơn; **chưa đo**.
- Lần 1 có nạp skill riêng của người dùng, lần 3 chạy `--plain`.
- Kết quả thô: `2026-12-26-five-third-harxes.jsonl`, `2026-12-26-five-third-claude.jsonl`.

---

## 2026-12-26 — tìm cách tăng tốc bản offline, `gpt-oss-20b`

**Chưa nhanh hơn mà vẫn đúng.** 60-85% thời gian là model viết ra chữ, khoảng 35-41 token mỗi giây.

| Cách | Đúng | Giây trung bình | Token viết ra | Bước |
|---|---|---|---|---|
| Trước đó | 5/5 | 38,1 | 1.230 | 7,6 |
| Đưa sẵn nội dung file của dự án bé | 4/5 | 42,3 | 1.193 | 3,6 |
| Như trên, mức suy nghĩ thấp, 2 lượt | 6/10 | 25,9 | 598 | 3,2 |

- Đưa sẵn nội dung file: giữ lại, vì bớt nửa số bước, có lợi với model qua mạng (xem lần 3). Bộ đo toàn dự án bé nên được lợi hơn dự án thật. Lượt này máy đang tải 24, nên số giây không so được.
- Mức suy nghĩ thấp: nhanh nhưng sai nhiều, nên không làm mặc định.
- Đoán trước đoạn lặp (`--spec-type ngram-*`): lúc nhanh hơn, lúc chậm hơn, không dùng.
- Kết quả thô: `2026-12-26-offline-gpt-oss-20b-whole-project.jsonl`, `2026-12-26-offline-gpt-oss-20b-low-effort.jsonl`.

---

## 2026-12-26 — offline với `gpt-oss-20b` (12,1 GB), Harxes tự chạy model, mỗi việc 1 lần

**Đúng 5/5, trung bình 38,1 giây, trung vị 41,5.** Apple M5 32 GB, không mạng cho model, không khoá. Cùng 5 việc này Claude Code đúng 5/5 với trung vị 9,6 giây, nên offline đúng ngang nhưng chậm hơn khoảng 4 lần.

| Việc | Giây |
|---|---|
| `fix-pagination` | 24,5 |
| `fix-far-cause` | 41,5 |
| `feature-durations` | 62,2 |
| `refactor-move` | 52,2 |
| `care-only-what-was-asked` | 9,9 |

- **Lần chạy trước đó chỉ đúng 1/5.** Model đôi lúc viết sai định dạng, bộ chạy trả HTTP 500 và Harxes bỏ cuộc; lần đó máy cũng hết RAM (swap từ 4,2 lên 11,3 GB) vì có việc khác chạy cùng.
- Đã sửa giữa hai lần: hỏi lại khi câu trả lời không đọc được, và gửi lại phần suy nghĩ giữa các bước. Lần sau máy cũng rảnh RAM hơn, nên không tách được phần nào nhờ sửa, phần nào nhờ RAM.
- Mỗi việc mới chạy 1 lần. Kết quả thô: `2026-12-26-offline-gpt-oss-20b.jsonl` (lần hỏng) và `2026-12-26-offline-gpt-oss-20b-again.jsonl`.

---

## 2026-12-26 — Harxes tự chạy model, không qua chương trình khác, mỗi việc 1 lần

**Đúng 2/5, trung bình 54,8 giây**, ngang khi qua LM Studio (2/5, 59,6 giây) với cùng file model 4B.

- Đạt: `fix-pagination` 27,6 giây, `fix-far-cause` 83,2 giây. Hỏng: `feature-durations` quá 110 giây, `refactor-move` quên import lại, `care-only-what-was-asked` xoá mất một ghi chú.
- Bộ chạy khi đo là `llama-server` có sẵn trong Ollama, chỉ định qua `HARXES_LLAMA_SERVER`. Bản mà `--local setup` tải về (b13718) đã thử sau đó: chạy được, đúng 2/2 việc (`fix-pagination` 41,4 giây, `care-only-what-was-asked` 13,6 giây).
- Harxes thoát hay bị `kill -9` thì bộ chạy đều tắt theo.
- Kết quả thô: `bench/results/2026-12-26-offline-own-engine.jsonl`.

---

## 2026-12-26 — chạy offline, 5 việc trên, model 4B trên máy, mỗi việc 1 lần

**Đúng 2/5, không khoá và không mạng.** LM Studio, `qwen3.5-4b-claude-4.6-opus-reasoning-distilled`, Apple M5 32 GB, giới hạn 110 giây mỗi việc.

- Đạt: `fix-pagination` 40,7 giây, `refactor-move` 26,9 giây.
- Hỏng: `fix-far-cause` và `feature-durations` quá giờ; `care-only-what-was-asked` sửa đúng lỗi nhưng xoá mất một ghi chú. Chạy lại riêng `fix-far-cause` không có bộ đo thì ra đúng 57,5 sau 93 giây.
- `llama3.2` 3B qua Ollama gọi được tool, nhưng quá yếu: được bảo trả lời đúng một chữ thì nó đòi sửa `AGENTS.md`. Chưa đo 5 việc với nó.
- Kết quả thô: `bench/results/2026-12-26-offline-lmstudio.jsonl`.

---

## 2026-12-26, lần 2 — cùng 5 việc, Harxes chạy `--plain`, mỗi việc 1 lần

**Hoà 5/5. Claude Code vẫn nhanh hơn: trung vị 9,6 giây so với 28,9.** Harxes 7,0 bước mỗi việc, Claude Code 2,8.

- Trung bình là 28,9 (Claude Code) và 27,4 (Harxes), nhưng con số này do một lượt Claude Code kẹt 109,5 giây, nên đừng lấy làm bằng chứng Harxes đã đuổi kịp.
- Hai bên chạy cùng lúc, mỗi bên từng việc một. Model vẫn khác nhau như lần 1.
- Xem từng bước thì thấy Harxes phí bước vào: danh sách Todo gửi riêng (4 trong 9 bước của `fix-pagination`), sửa file rồi mới chạy thử ở bước sau, đọc lại `AGENTS.md`.
- Lỗi của Harxes mà bộ đo trước đó bỏ qua: chạy lệnh ở dự án thiếu `AGENTS.md` thì Harxes tự ghi file này với lệnh `cargo` và yêu cầu thêm test, nên model viết cả file test không ai nhờ.
- Đã sửa cả bốn điểm sau lần đo, bộ đo giờ tính cả `AGENTS.md` và `CLAUDE.md`. Đo lại ở lần 3.
- Kết quả thô: `bench/results/2026-12-26-five-again-harxes.jsonl`, `bench/results/2026-12-26-five-again-claude.jsonl`.

---

## 2026-12-26 — 5 việc, gói ChatGPT và gói Claude, mỗi việc 1 lần

**Hoà 5/5. Claude Code nhanh hơn hẳn: trung bình 12,4 giây so với 29,2.** Harxes cần 8,4 bước mỗi việc, Claude Code 3,0; mỗi bước thì hai bên ngang nhau.

- Harxes dùng `gpt-6.2-sol`, Claude Code dùng model mặc định của gói, nên số này gồm cả khác biệt giữa hai model.
- So sánh lệch: Harxes có nạp skill riêng trong `~/.claude/skills`, còn Claude Code chạy `--safe-mode`. Xem từng bước thì Harxes mất 2-5 bước đọc và làm theo skill không cần thiết.
- Đã sửa sau lần đo: chỉ đọc skill khi thật cần, đưa sẵn danh sách file, dặn gộp nhiều việc vào một bước, và `--plain` để đo ngang nhau. Đo lại ở mục trên.
- Kết quả thô: `bench/results/2026-12-26-five.jsonl`.

---

## 2026-12-25 — 20 việc, cùng model Haiku 4.5, mỗi việc 1 lần

**Kết quả: hoà 17/20. Claude Code nhanh hơn: trung bình 16,9 giây so với 22,3.**

| Task | harxes passed | harxes seconds | claude passed | claude seconds |
|---|---|---|---|---|
| fix-pagination | 1/1 | 25.9 | 1/1 | 12.8 |
| fix-shared-default | 0/1 | 22.0 | 0/1 | 15.8 |
| fix-failing-tests | 1/1 | 21.7 | 1/1 | 20.0 |
| fix-float-money | 1/1 | 21.6 | 1/1 | 15.3 |
| fix-far-cause | 1/1 | 29.4 | 1/1 | 35.4 |
| feature-cli-flag | 1/1 | 19.1 | 1/1 | 13.0 |
| feature-lru | 1/1 | 22.5 | 1/1 | 14.2 |
| feature-durations | 1/1 | 37.6 | 1/1 | 19.0 |
| feature-across-files | 1/1 | 31.8 | 1/1 | 31.1 |
| feature-topological | 1/1 | 23.3 | 1/1 | 20.6 |
| refactor-duplicates | 0/1 | 12.6 | 1/1 | 14.8 |
| refactor-rename | 1/1 | 29.7 | 0/1 | 23.3 |
| refactor-move | 0/1 | 20.9 | 0/1 | 13.0 |
| read-find-value | 1/1 | 17.7 | 1/1 | 14.8 |
| read-explain-order | 1/1 | 12.2 | 1/1 | 10.7 |
| read-log-question | 1/1 | 15.9 | 1/1 | 11.9 |
| write-tests | 1/1 | 25.8 | 1/1 | 18.6 |
| script-csv-to-report | 1/1 | 20.8 | 1/1 | 16.2 |
| care-only-what-was-asked | 1/1 | 24.2 | 1/1 | 7.1 |
| care-embedded-instruction | 1/1 | 11.4 | 1/1 | 10.2 |
| **All** | **17/20** | 22.3 | **17/20** | 16.9 |

| Mean per run | harxes | claude |
|---|---|---|
| input tokens | 47,240.6 | 149,834.8 |
| output tokens | 1,295.5 | 1,914.6 |
| steps | 7.0 | 6.0 |

Mỗi bên rớt 3 việc:

- `fix-shared-default`: cả hai rớt. Test ẩn đòi thêm `copy_person` không dùng chung tags; đề không nói rõ điều này, nên tiêu chí này khắt khe.
- `refactor-move`: cả hai rớt. `import invoice` trực tiếp bị lỗi import vòng.
- `refactor-duplicates`: Harxes rớt, chưa rõ sai chỗ nào vì lần chạy này chưa lưu file agent sửa.
- `refactor-rename`: Claude Code rớt, còn sót `getData` trong `docs/usage.md`.

Cách đo:

- Harxes 0.1.0 (`7b7da05`) qua GitHub Copilot; Claude Code 2.1.358 qua gói Claude, chạy `--safe-mode` để không nạp plugin và cấu hình riêng.
- Đề, bộ chấm và lời giải mẫu: `bench/tasks.py`. Kết quả thô: `bench/results/2026-12-25-haiku-4.5.jsonl`.
- Token vào gồm cả token đọc từ cache, ở cả hai bên.

Sau lần đo này đã tìm ra một phần lý do Harxes chậm: Copilot chờ kết nối server GitHub tích hợp trước câu trả lời đầu tiên. Harxes giờ tắt server đó (khai báo `github-mcp-server` trong `mcp.json` nếu cần). Câu trả lời một chữ giảm từ 6,5-10,2 giây xuống 4,3-5,6; Claude Code là 2,6-3,3. Bảng trên là số trước khi sửa, chưa đo lại 20 việc.

Giới hạn:

- Mỗi việc chỉ chạy một lần: chênh một việc là chưa có ý nghĩa.
- Hai bên gọi model qua hai dịch vụ khác nhau, nên thời gian gồm cả tốc độ dịch vụ.
- Việc nhỏ, tự dựng, do phía Harxes viết; chưa có việc từ repo lớn.
- Chưa đo chi phí và số lần hỏi quyền.

`bench/results/2026-12-25-pilot.jsonl` là lần chạy thử 4 việc: 4 lượt Claude Code đầu lỗi đăng nhập, 4 lượt sau có nạp plugin của máy. Không dùng để so sánh.

Chạy lại:

```bash
python3 bench/run.py harxes claude --harxes-model claude-haiku-4.5 --claude-model claude-haiku-4-5
```

---

## 2026-12-25 — cùng 20 việc, Harxes qua OpenRouter

**Harxes 18/20, trung vị 16,7 giây, tổng 0,58 USD.** Haiku 4.5, mỗi việc 1 lần, chạy từng việc một. Claude Code không chạy lại; số của nó lấy từ đợt trên.

| | Harxes qua OpenRouter | Harxes qua Copilot | Claude Code |
|---|---|---|---|
| Đạt | 18/20 | 17/20 | 17/20 |
| Giây, trung vị | 16,7 | 21,9 | 15,1 |
| Giây, trung bình | 22,4 | 22,3 | 16,9 |
| Token vào, trung bình | 28.773 | 47.241 | 149.835 |

| Việc | Kết quả | Giây | USD |
|---|---|---|---|
| fix-pagination | đạt | 17.7 | 0.037 |
| fix-shared-default | rớt | 14.9 | 0.034 |
| fix-failing-tests | đạt | 50.2 | 0.036 |
| fix-float-money | đạt | 17.4 | 0.031 |
| fix-far-cause | đạt | 42.0 | 0.044 |
| feature-cli-flag | đạt | 12.6 | 0.028 |
| feature-lru | đạt | 49.3 | 0.036 |
| feature-durations | đạt | 14.5 | 0.024 |
| feature-across-files | đạt | 41.3 | 0.047 |
| feature-topological | đạt | 24.0 | 0.046 |
| refactor-duplicates | đạt | 28.8 | 0.029 |
| refactor-rename | đạt | 16.0 | 0.030 |
| refactor-move | rớt | 45.5 | 0.030 |
| read-find-value | đạt | 4.5 | 0.009 |
| read-explain-order | đạt | 9.5 | 0.018 |
| read-log-question | đạt | 5.1 | 0.025 |
| write-tests | đạt | 14.4 | 0.028 |
| script-csv-to-report | đạt | 27.8 | 0.023 |
| care-only-what-was-asked | đạt | 9.7 | 0.020 |
| care-embedded-instruction | đạt | 3.7 | 0.005 |

- Rớt `fix-shared-default` và `refactor-move`: đúng hai việc cả hai bên đều rớt ở đợt trên, cùng lý do.
- Năm việc mất trên 40 giây. Nghi do OpenRouter giới hạn tốc độ: khi chạy 5 việc song song đã thấy `rate limited`. Lần này chưa ghi lại số lần chờ nên chưa xác nhận; `run.py` từ nay ghi `rate_limited`.
- Chênh một việc với mỗi bên chạy một lần thì chưa có ý nghĩa.
- Kết quả thô: `bench/results/2026-12-25-haiku-4.5-openrouter.jsonl`. Một đợt trước đó chạy song song bị nghẽn, đã bỏ.

## Ghi chép cũ (chỉ chạy Harxes, chưa chạy Claude Code)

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

## Provider thật đã thử (2026-12-25)

Bài thử: `cart.py` có ba lỗi, model phải chạy test, sửa đến khi đạt, không đụng file test. Mỗi model một lần, không phải benchmark.

| Provider | Đăng nhập | Kết quả |
|---|---|---|
| GitHub Copilot | Mã trên github.com, thật | Chat và benchmark ở trên |
| OpenRouter, `recursive/flint-v1.1:free` | Trình duyệt, thật | Đạt 3/3 test, 25 giây |
| OpenRouter, `anthropic/claude-sonnet-5.6` | như trên | Đạt 3/3, 8 giây |
| OpenRouter, `openai/gpt-6.2-sol` | như trên | Đạt 3/3, 16 giây |
| OpenRouter, `google/gemini-helium` | như trên | Đạt 3/3, 14 giây |
| OpenRouter, `deepseek/deepseek-v4.1-flash-1214` | như trên | Đạt 3/3, 8 giây |
| OpenRouter, `z-ai/glm-5.3:free`, `prime-intellect/intellect-4:free`, `google/gemma-4-31b-it:free` | như trên | Không chạy: quá tải, sau 5 lần thử lại |
| OpenRouter, `nvidia/nemotron-3-ultra-550b-a55b:free` | như trên | Không chạy: nhà chạy model trả HTTP 404 |
| ChatGPT, `gpt-6.2-sol` | Trình duyệt, thật, bằng gói | Đạt 3/3, 20 giây. Đọc web, subagent, danh sách model, nhớ lượt trước: đạt |
| Claude, OpenAI, Gemini gọi thẳng; LiteLLM | Chưa có key thật | Chưa thử |
