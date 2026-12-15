# G02 spike: theo dõi thay đổi của agent

Spike này kiểm hai ý của `02a` trước khi G06 đóng băng interface: trạng thái hunk suy ra từ (B, A, C) cộng nhật ký quyết định (ADR-03), và baseline nhiều lớp dựng lại từ transcript CLI (ADR-01, ADR-02). Crate nằm ngoài workspace Moon (`[workspace]` rỗng trong `Cargo.toml`). Không crate nào của Moon phụ thuộc vào nó, và nó không được merge vào API.

```
CARGO_TARGET_DIR=…/moon-wt/_target/spike cargo test   # trong spikes/agent_changes
```

## Kết luận và giới hạn

Spike chứng minh được:
- Mô hình (B, A, C) + nguồn gốc từng dòng: trong các chuỗi thao tác proptest sinh ra (agent ghi cả file hoặc sửa một phần dòng, người chèn hoặc thay dòng bằng chữ duy nhất `human-N`, Accept, Reject, Undo), (a) Reject không làm giảm số dòng có nguồn gốc Human, (b) mọi dòng người gõ mà agent chưa ghi đè vẫn còn trong C hoặc trong ảnh "trước" của một quyết định đã ghi, (c) I2–I4 đúng. Đây là bản yếu hơn I1 ở 02a §1.12: proptest không chạy undo để chứng minh ảnh đó khôi phục được, không theo dõi dòng người mà chính agent đã thay, và chỉ dùng chữ duy nhất (dòng trùng chữ, dòng trắng có test ví dụ riêng trong `tests/findings.rs`).
- Ledger, kill tiến trình con thật ở 5 điểm. Mỗi nhóm test kiểm đúng những điều sau:
  - Sau chụp baseline và lần ghi của agent: blob B còn trên đĩa, file là bản agent, recover không có gì để làm.
  - Giữa `applying` và lần ghi file (quyết định thô, `apply`): recover `Cancelled`, file giữ nguyên, recover lần hai rỗng.
  - Sau lần ghi file (quyết định thô): recover `Completed`, file là `after`, recover lần hai rỗng.
  - Trong `decide` có review, ở ba điểm (trước ghi, sau ghi, trước `applied`): recover đúng kết quả, review đã nạp có C trùng với file và hunk đúng như mong đợi, recover lần hai rỗng, review nạp lại không đổi.
  - Ngay sau khi đổi chỗ đè lên một sửa của người: recover `Conflict`, file và review có lại chữ của người, Reject các hunk còn Pending vẫn giữ chữ đó, recover lần hai rỗng, không còn file tạm.
  - Ngoài ra (không phải điểm kill riêng): người sửa file sau crash thì recover `Conflict`, file giữ chữ của người, và review coi chữ đó là của người.
- Baseline: lấy đúng B cho các fixture tổng hợp theo dạng frame của Claude và Codex. File không lấy được B đáng tin thì `Unavailable` và Reject bị từ chối.

Spike chưa chứng minh, G15 phải chứng minh:
- Tiến trình khác ghi đè đúng đường dẫn đó trong lúc đổi chỗ, hoặc ghi tiếp sau đó. Spike phát hiện được việc ghi chen trước khi đổi chỗ, nhưng không chặn được mọi kiểu ghi đồng thời. G15 cần coi buffer là nơi ghi duy nhất cho file đang mở và coi thay đổi do watcher báo là conflict, kèm test. Đây là giả định thiết kế, chưa có bằng chứng.
- Transcript thật của Claude và Codex (fixture ở đây là tổng hợp), watcher thật, `F_FULLFSYNC`, Undo sau khi khởi động lại.
- Diff theo dòng: đủ cho các bất biến trong test, nhưng gây conflict nhiều hơn khi agent sửa dòng của người. Chưa chứng minh là đủ về trải nghiệm.

## Mô hình (`src/model.rs`)

- `FileReview` giữ ba văn bản cho một cặp (phiên, file): B baseline, A kết quả agent, C hiện tại. Không lưu trạng thái hunk.
- Hunk = vùng khác nhau của diff(B, C) theo dòng. Hunk là `Pending` khi diff(B, A) có đúng vùng đó với cùng nội dung; ngược lại là `Conflicted`.
- Sửa của người ở vùng không chạm hunk agent được gộp vào cả B và A. Vì vậy nó không bao giờ hiện thành thay đổi của agent, và Reject không xoá được nó. Sửa chạm (giao hoặc kề) một hunk agent chỉ ở lại trong C, nên hunk đó thành `Conflicted`.
- Accept: B ← C trên vùng. Reject: C ← B trên vùng. Resolve: `KeepMine` (B ← C) hoặc `RestoreBaseline` (C ← B), chỉ dùng cho hunk `Conflicted`.
- Undo: mỗi quyết định lưu ảnh (B, A, C) trước và sau. Undo chỉ chạy khi trạng thái hiện tại đúng bằng ảnh "sau", để không đè lên sửa đổi đến sau quyết định.

Bất biến 02a §1.12 được kiểm bằng proptest (`tests/invariants.rs`, 512 ca mỗi test): một bản yếu của I1 (xem "Kết luận và giới hạn"), I2 Reject hết thì C == B gốc, I3 Accept hết thì B == C, I4 undo ∘ quyết định = đồng nhất. I5 được kiểm ở ledger (`tests/ledger.rs`) cho các điểm crash liệt kê ở đầu file.

## Baseline từ transcript (`src/baseline.rs`, `src/transcript.rs`)

| Lớp | Ở spike | Nguồn tín hiệu |
|---|---|---|
| L1 PreWrite | đọc đĩa lúc CLI xin quyền ghi | Claude: `control_request` `can_use_tool` với `Edit`/`MultiEdit`/`Write`/`NotebookEdit` (`input.file_path`). Codex: server request `item/fileChange/requestApproval` (`params.changes[].path`), CLI chờ `{"decision"}` rồi mới ghi |
| L3 Shadow | chép file dirty hoặc untracked lúc `begin_turn`, giới hạn kích thước mỗi file | git status |
| L4 GitIndex | blob index; file chưa tồn tại thì B rỗng | git index |
| L5 Unavailable | không có B; Reject bị từ chối | ngoài git, file không được shadow |

Transcript chỉ chứa giao thức, không chứa tác động lên đĩa. Fake agent đọc thêm dòng `{"fake": "write" | "human_edit" | "turn_end"}` để mô phỏng tác động đó. Fixture trong `tests/fixtures/` là bản tổng hợp theo đúng dạng frame mà `plugin_agent_claude` và `plugin_agent_codex` đang xử lý, không phải transcript thật của Han, nên không chứa dữ liệu cá nhân.

Kết quả (`tests/replay.rs`, 8 test xanh):
- Claude có cổng: B của file dirty là nội dung trên đĩa ngay trước khi ghi (gồm cả dòng chưa commit). File mới có B rỗng. Yêu cầu quyền `Bash` không bị coi là cổng ghi.
- Codex có cổng: một lần approval phủ mọi file trong patch.
- Codex ở mode tự ghi (không có cổng): file dirty lấy B từ shadow, file sạch lấy từ git index, file mới tạo có B rỗng.
- Reject hết thì workspace trở về như trước turn với cả ba fixture.
- Nếu không có shadow, Reject trả file dirty về bản index và **mất dòng người chưa commit**. Đây là lý do bắt buộc có L3.
- Ngoài git, file không được shadow sẽ không có B và Reject bị từ chối. Hành vi này đúng như L5.

## Nhiều phiên cùng một file (`src/layers.rs`)

Mỗi phiên có một `FileReview` riêng. B của phiên đó là văn bản ngay trước lần ghi đầu tiên của nó, nên đã chứa thay đổi Pending của các phiên trước. Mọi thay đổi do người khác làm (người dùng, phiên khác, quyết định ở lớp khác) tới mỗi lớp như một sửa từ bên ngoài: không chạm hunk của lớp thì gộp vào B và A của lớp đó, chạm thì hunk thành `Conflicted`. Kết quả (`tests/layers.rs`, 5 test xanh):
- Hai phiên sửa hai vùng khác nhau: mỗi hunk thuộc đúng phiên của nó, và hunk của Codex không hiện thành thay đổi của Claude.
- Codex ghi đè hunk Pending của Claude: hunk Claude thành `Conflicted`, Reject của Claude bị chặn.
- Reject của Codex trả hunk Claude về `Pending`. Reject tiếp Claude thì file về đúng bản gốc.
- Accept của Codex không ảnh hưởng Claude. Lớp dưới review xong thì được gỡ, lớp trên thành baseline gốc.

Spike chưa phân biệt "Conflicted bởi người" với "bởi phiên khác" (02a `ConflictSource`). G15 cần ghi nguồn khi lan sửa sang lớp khác.

## Ledger và khôi phục sau crash (`src/ledger.rs`)

Blob lưu theo địa chỉ nội dung (ghi file tạm, fsync, rename, fsync thư mục). Quyết định ghi hai pha vào log JSON-lines, fsync sau mỗi dòng. Test (`tests/ledger.rs`) chạy một tiến trình con thật và `abort()` nó ở ba điểm:

| Crash ở | Sau khi mở lại | Kết quả |
|---|---|---|
| ngay sau `capture_baseline` và lần ghi của agent | blob B còn trên đĩa | B không mất (NFR-08) |
| giữa `applying` và lần ghi file | file vẫn là `before` | `Cancelled`; chạy recover lần nữa không đổi gì |
| sau lần ghi file, trước `applied` | file đã là `after` | `Completed` |
| như dòng 2, rồi người sửa file trước khi mở lại | file không khớp bên nào | `Conflict`, không đụng file |

Chi phí `capture_baseline` (đọc file, ghi blob, fsync, rename, fsync thư mục), trung vị 15 lần trên máy Han (Apple Silicon, SSD):

| Kích thước | Trung vị |
|---|---|
| 1 KB | 6,4 ms |
| 100 KB | 6,7 ms |
| 1 MB | 9,6 ms |

Ước lượng < 20 ms của ADR-02 đúng. Chi phí chủ yếu nằm ở fsync, không ở kích thước file. Lưu ý: `sync_all` trên macOS là `fsync`, không phải `F_FULLFSYNC`. Muốn bền cả khi mất điện thì G15 phải dùng `F_FULLFSYNC`, và lúc đó con số sẽ cao hơn. Cần đo lại trong G15.

## Sửa theo review G02-1 (Codex)

| Mục | Lỗi Codex tìm ra | Cách sửa | Test |
|---|---|---|---|
| 1 | So theo nội dung: dòng người gõ trùng chữ với dòng agent, hoặc dòng trắng, bị Reject xoá | Mỗi dòng của C mang một `Origin` (Baseline, Agent, Human, OtherSession), giữ theo vị trí qua mọi thay đổi bằng diff. Hunk có dòng Human thì không bao giờ `Pending` | `tests/findings.rs`: dòng trùng chữ agent, dòng trắng, 5 lần agent ghi lại |
| 2 | File tạm tên cố định `*.moon-tmp` bị truncate, xoá file người dùng nằm cạnh | Tên tạm mới cho mỗi lần ghi, tạo bằng `create_new` (không truncate, không theo symlink), dọn khi lỗi | `apply_leaves_neighbour_files_alone` |
| 3 | File dirty vượt giới hạn shadow rơi về git index, Reject xoá chữ chưa commit; sửa của người sau `begin_turn` không vào shadow | File dirty không shadow được → `Unavailable`, Reject bị từ chối. Sửa của người trước lần ghi đầu của agent cập nhật shadow | `dirty_file_over_the_shadow_limit_has_no_baseline`, `human_edit_before_the_first_ungated_write_is_kept` |
| 4 | I5 chưa chứng minh; dòng log ghi dở chưa xử lý | Ledger lưu trạng thái review (B, A, C + origin từng dòng) và dựng lại được. Dòng log cuối ghi dở thì bị cắt bỏ; dòng hỏng ở giữa log thì dừng với lỗi | `review_state_survives_a_crash` (kill tiến trình con, so hunk, trạng thái, origin), `torn_last_log_line_is_dropped_and_logging_continues` |

Mục 5 (ADR chuyển Accepted) chờ Han ở cổng A, không tự đổi. Undo không qua được restart trong spike (lịch sử quyết định không được lưu); G15 cần lưu cả lịch sử này nếu muốn ⌘Z sau khi mở lại.

## Sửa theo review G02-2 (Codex)

| Mục | Lỗi | Cách sửa | Test |
|---|---|---|---|
| 1 | Agent sửa một phần dòng người gõ (thêm `!`): diff theo dòng gán cả dòng cho Agent, hunk thành Pending, Reject xoá chữ người | Dòng mang `Origin::Human` mà bị agent hoặc phiên khác sửa thì vẫn giữ `Human`. Muốn lấy bản agent thì dùng `Resolution::TakeAgent` | `agent_editing_part_of_a_person_line_does_not_take_it_over`; proptest thêm bước agent sửa một phần dòng và kiểm Reject không giảm số dòng Human |
| 2 | Snapshot review không gắn với giao dịch quyết định, crash giữa chừng làm review lệch file | `Ledger::decide` ghi trong cùng một dòng log `applying` cả hai snapshot review (trước, sau). Recover trỏ review về snapshot khớp với file; file bị sửa sau crash thì lấy snapshot trước và coi nội dung file là sửa của người | `review_follows_the_file_after_a_crash_inside_a_decision` (kill trước và sau khi ghi file), `person_edit_after_a_crash_inside_a_decision_is_kept_as_theirs` |

Hệ quả của mục 1: diff theo dòng vẫn đủ cho đúng đắn, nhưng làm conflict nhiều hơn khi agent sửa dòng người. G15 có thể dùng diff theo ký tự (như `action_log`) để giảm conflict; đó là tối ưu, không phải điều kiện an toàn.

## Sửa theo review G02-3 (Codex)

| Mục | Lỗi | Cách sửa | Test |
|---|---|---|---|
| 1 | `decide` ghi đè file mà không kiểm file còn như lúc dựng quyết định, nên sửa mới của người bị mất | Chỉ ghi khi file còn đúng `before`. Trên macOS, file mới được đổi chỗ bằng `renamex_np(RENAME_SWAP)`, rồi so lại nội dung vừa bị thay. Nếu có ai ghi chen vào giữa thì đổi lại, không ghi gì và log `conflict` | `decision_refuses_to_overwrite_a_newer_person_edit` |
| 2 | Crash sau `applied` nhưng trước khi cập nhật con trỏ review thì review lệch file | Đổi thứ tự: ghi file → cập nhật con trỏ review → `applied`. Crash ở bất kỳ điểm nào trước `applied` thì recover trỏ review lại cho khớp file; sau `applied` thì con trỏ đã đúng sẵn | `review_follows_the_file_after_a_crash_inside_a_decision` (3 điểm crash), `recovery_is_idempotent_after_a_crash_before_applied` |

Phạm vi của bằng chứng: xem "Kết luận và giới hạn" ở đầu file. Sau review G02-4, đường dẫn file tạm được ghi vào log trước khi đổi chỗ; nếu Moon chết ngay sau khi đổi chỗ đè lên sửa của người, recover đặt sửa đó trở lại (`crash_right_after_swapping_over_a_person_edit_puts_it_back`, `edit_between_check_and_swap_is_swapped_back`).

## Phát hiện cần đưa vào G06/G15

1. **Phải giữ cổng L1 cho Codex.** Ở mode auto, Codex chỉ gửi `item/started` (`fileChange`) mà không chờ. Lúc đó file đã hoặc sắp bị ghi, nên B chỉ đáng tin nếu có shadow hoặc git index. Đề xuất cho G25: luồng mặc định chạy Codex với approval cho file change, rồi broker tự trả `accept` sau khi `capture_baseline` xong (đúng Q3 "luồng mặc định không dùng mode tự ghi của CLI").
2. **Lần ghi thứ hai "rửa" sửa của người nằm trong hunk agent.** Người sửa bên trong hunk agent, hunk thành `Conflicted`. Nếu agent sau đó ghi lại cả file, A = C mới chứa luôn chữ người, hunk thành `Pending`, và Reject sẽ xoá chữ người. Chữ đó vẫn khôi phục được bằng Undo, nên I1 bản yếu vẫn đúng, nhưng người dùng không thấy cảnh báo. Phiên 2 đã sửa: `FileReview` giữ danh sách dòng người gõ bên trong hunk agent; hunk nào còn hiện một dòng như vậy luôn là `Conflicted`, kể cả sau khi agent ghi lại (`tests/findings.rs`). Sau review G02-1, nguồn gốc được giữ theo vị trí dòng (`Origin` cho từng dòng của C), không so nội dung nữa.
3. **File agent tạo mới:** Reject cho ra file rỗng. G15 phải xoá file (và thư mục rỗng do agent tạo), nghĩa là ledger cần cờ `created` (đã có trong schema 02a §1.6).
4. **Hunk kề nhau:** sửa của người kề sát hunk agent được coi là chạm và gây `Conflicted`. Cách này an toàn hơn (không gộp nhầm) nhưng sẽ báo conflict nhiều hơn `action_log` của Zed. Cần đo trên transcript thật ở phiên 2.
5. **Sửa của người không gộp được thì phải được giữ như chữ của người.** Proptest phiên 2 tìm ra ca: agent chèn hai dòng, Reject một dòng (A vẫn còn dòng đó), rồi người chèn dòng mới ngay cạnh. Lúc này B, A, C không còn thẳng hàng nên sửa của người không gộp được vào B. Trước khi sửa, dòng của người chỉ nằm trong C, và lần Reject sau xoá mất nó. Sau khi sửa, dòng đó vào danh sách chữ của người. Proptest giờ kiểm thêm: trong các chuỗi thao tác được sinh, Reject không làm giảm số dòng do người gõ.
6. Diff theo dòng đủ cho các bất biến trong test (xem "Kết luận và giới hạn"). Port `action_log` (02a §1.2, đang ghi **[suy đoán]**) không bắt buộc cho đúng đắn, chỉ cần nếu muốn hunk mịn hơn dòng.

## Phiên sau

- Phiên 2 (xong): phát hiện 2 và 5 đã sửa, có `Resolution::TakeAgent`.
- Phiên 3 (xong): nhiều phiên cùng một file, ledger hai pha với test kill tiến trình con, đo `capture_baseline`.
- Cuối: cập nhật ADR-01..05 trong 02a theo phát hiện (vẫn là **Proposed**), gửi Codex review chéo, Han xác nhận ở cổng A.
