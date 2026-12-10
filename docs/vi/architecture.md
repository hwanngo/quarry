# Kiến trúc

Chín crate. Ranh giới được vạch sao cho mỗi crate có thể sai một mình và kiểm
thử được mà không cần những crate còn lại.

```
quarry-core        kiểu dữ liệu, trait, lỗi, cấu hình     (không I/O)
  ├── quarry-llm        cổng mô hình: hai giao thức, streaming, cache
  ├── quarry-sandbox    hàng rào SQL trên cây cú pháp
  ├── quarry-connectors postgres · tệp · sheets · rest
  ├── quarry-retrieval  chỉ mục cấu trúc dữ liệu trên pgvector
  ├── quarry-agent      vòng lặp và các công cụ
  ├── quarry-api        HTTP, SSE, xác thực, phân tách tenant
  ├── quarry-mcp        đúng bộ công cụ ấy qua stdio JSON-RPC
  └── quarry-eval       bộ câu hỏi và bộ chấm
```

## Vì sao ranh giới nằm ở đó

**`core` không làm I/O.** Nó giữ những kiểu dữ liệu mà mọi crate khác thống
nhất, và không thứ gì trong đó hỏng theo kiểu đáng quan tâm. Nhờ vậy nó là
crate duy nhất không bao giờ cần mock.

**`sandbox` không biết cơ sở dữ liệu là gì.** Nó nhận SQL cùng một chính sách
rồi trả về SQL đã viết lại, hoặc một lỗi. Không kết nối, không async, không
mạng. Vì thế nó có hơn 60 bài kiểm thử đơn vị chạy trong vài mili-giây, và
cũng vì thế đó là chỗ nên đọc đầu tiên.

**`llm` không biết tác nhân là gì.** Nó nhận `ChatRequest`, trả `ChatResponse`.
Toàn bộ vòng lặp nằm trong `agent`.

**`agent` không biết HTTP là gì.** Nó phát `AgentEvent` lên một kênh mpsc.
`api` biến chúng thành khung SSE, còn `mcp` bỏ qua. Cả hai crate ấy đều không
thể thay đổi cách tác nhân hành xử.

**`mcp` tồn tại vì bộ công cụ mới là phần giá trị.** Cho một client MCP quyền
chạy SQL trần là một sản phẩm khác và tệ hơn hẳn; cho nó đúng bộ công cụ này
nghĩa là mọi hàng rào đều áp dụng cho nó.

## Cổng mô hình

Một mô hình là **giao thức cộng base URL**, không bao giờ là tên nhà cung cấp:

```yaml
models:
  - name: fast
    protocol: openai        # hoặc anthropic
    base_url: http://localhost:11435/v1
    model: qwen2.5-coder-7b
```

`protocol` quy định cách dựng yêu cầu. `base_url` quy định gửi đi đâu.
llama.cpp, vLLM, Ollama, OpenRouter, Together và OpenAI đều nói giao thức thứ
nhất, nên tất cả đi chung một nhánh mã và không cái nào là đặc biệt.

Một enum theo nhà cung cấp sẽ đồng nghĩa với việc thêm một biến thể cho mỗi
endpoint vốn đã nói giao thức Quarry xử lý được — và một người dùng không trỏ
được nó vào endpoint trong mạng nội bộ của chính họ.

### Định tuyến

Mô hình nhỏ xử lý phần lớn câu hỏi. Mô hình lớn tiếp quản khi:

- câu hỏi mang tính phân tích (`vì sao`, `so sánh`, `xu hướng`, `why`,
  `compare`, `trend`)
- bước truy hồi trả về nhiều bảng, nên riêng phần cấu trúc dữ liệu đã lớn
- cửa sổ ngữ cảnh của mô hình nhỏ không chứa nổi prompt

Mỗi lần chạy đều ghi lại đã dùng mô hình nào và vì sao, còn giao diện hiện lý
do bằng chữ. `fast · mô hình thường dùng` và `smart · câu hỏi mang tính phân
tích` là hai sự thật khác nhau, và người dùng xứng đáng được biết cái nào đã
áp dụng.

## Truy hồi

Cấu trúc dữ liệu thật không nhét vừa một prompt, nên các bảng liên quan được
tìm trước.

Mỗi bảng thành một tài liệu: tên bảng, mô tả, các cột và kiểu, cùng mọi chú
thích quản trị viên thêm vào. Nhúng vào pgvector với chỉ mục HNSW theo khoảng
cách cosine.

**Kèm một nhánh dự phòng theo từ khoá**, và điều này quan trọng hơn vẻ ngoài
của nó. Tiếng Việt rất hay được gõ không dấu — `khach hang` thay cho
`khách hàng`. Một tìm kiếm thuần vector trên mô hình không được huấn luyện với
thói quen đó sẽ trượt. Nhánh dự phòng bỏ dấu ở cả hai phía trước khi so khớp,
nên nó không trượt.

## Vòng lặp tác nhân

```
  truy hồi các bảng liên quan
  định tuyến tới một mô hình
  ┌──→ gọi mô hình kèm danh sách công cụ nó được dùng
  │    ├─ nó trả lời                       → xong
  │    ├─ nó gọi công cụ đọc               → chạy qua sandbox, đưa kết quả về
  │    ├─ nó gọi công cụ ghi               → dừng, ghi một thao tác chờ duyệt
  │                                          (chỉ khi đã khai outputs.targets;
  │                                           mặc định rỗng, nên không có công
  │                                           cụ ghi nào được cấp)
  │    └─ công cụ lỗi                      → đưa lỗi về, để nó tự sửa
  └────┘
  giới hạn bởi: số bước · ngân sách token · đồng hồ · số lần lỗi lặp lại
```

Bốn giới hạn, vì chúng bắt bốn kiểu hỏng khác nhau. Số bước bắt vòng lặp.
Ngân sách token bắt ngữ cảnh phình ra mỗi lượt. Đồng hồ bắt nhà cung cấp nhận
kết nối rồi im lặng — nó chặn **toàn bộ lần chạy**, không phải khoảng trống
giữa các bước, vì một giới hạn chỉ kiểm tra giữa các bước thì không thể dừng
một bước không bao giờ kết thúc. Số lần lỗi lặp lại bắt việc mô hình chạy lại
đúng câu truy vấn hỏng với một bí danh khác.

### Lỗi công cụ không phải lỗi lần chạy

Một câu truy vấn hỏng được đưa ngược về cho mô hình dưới dạng kết quả công cụ,
kèm đúng thông báo cơ sở dữ liệu đã trả. Đó là cách một cột thiếu trở thành
câu truy vấn đã sửa thay vì một lời xin lỗi. Ba lần hỏng giống hệt nhau thì
kết thúc lần chạy, vì tới đó mô hình không còn đang sửa gì nữa.

## Ranh giới tenant

Phạm vi workspace nằm ở **middleware**, không nằm trong từng handler. Handler
nhận vào một `AuthedUser` đã mang sẵn `workspace_id` đã xác thực, và mọi câu
truy vấn đều bind giá trị đó.

Một handler quên `WHERE workspace_id = $1` là làm lộ dữ liệu của công ty khác.
Cách để không có lỗi đó là khiến người ta không viết nổi handler nếu chưa cầm
giá trị ấy trong tay, chứ không phải trông vào trí nhớ.

## Lỗi

42 mã lỗi ổn định kèm tham số máy đọc được:

```rust
QuarryError::new(ErrorCode::SqlTableNotAllowed)
    .param("table", "payroll")
    .param("allowed", "orders, customers, products")
```

Backend không bao giờ ghép câu cho người đọc. Frontend có từ điển riêng cho
mỗi ngôn ngữ, và một bài kiểm thử đọc `crates/core/src/error.rs` rồi báo hỏng
nếu thiếu mã nào ở bất kỳ ngôn ngữ nào.

Một backend tự định dạng văn xuôi tiếng Anh thì không dịch được nếu không sửa
Rust, và bản dịch sẽ lệch ngay khi ai đó thêm một mã mới.

**Tham số phải đi hết chặng đường**, nếu không cả cơ chế đứt ở bước cuối:
giao diện cầm câu "Bảng {table} không được phép" mà không có gì để điền vào.
Chúng đi theo sự kiện của tác nhân, nằm lại ở `agent_runs.error_params` và
`agent_steps.error_params`, rồi trở ra cùng lần chạy và từng bước của nó — để
màn lịch sử dựng đúng câu mà nhật ký trực tiếp đã hiện. Một bộ vẽ lo cả hai,
và điều đó chỉ làm được khi cả hai nhận cùng nguyên liệu.
