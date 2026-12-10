# Cấu hình

Hai chỗ, chia theo một nguyên tắc: **`config.yaml` commit được, biến môi
trường thì không.** Thứ gì mà nằm trong git là rò rỉ thì không có trường trong
tệp này.

## config.yaml

```yaml
models:
  - name: fast
    protocol: openai              # openai | anthropic
    base_url: http://localhost:11435/v1
    model: qwen2.5-coder-7b
    api_key_env: LOCAL_KEY        # TÊN biến, không bao giờ là khoá
    timeout_s: 600                # mô hình nguội phải nạp trọng số trước
    max_tokens: 4096
    price_in_per_mtok: 0.0        # cho cột chi phí; để 0 với mô hình nội bộ
    price_out_per_mtok: 0.0

  - name: smart
    protocol: openai
    base_url: http://localhost:11435/v1
    model: qwen2.5-72b
    timeout_s: 600

routing:
  default: fast
  hard_questions: smart           # câu hỏi phân tích, nhiều bảng
  embeddings: fast

cache:
  enabled: true
  ttl_s: 3600
  max_entries: 1000

limits:
  max_steps: 12                   # vòng lặp dừng ở đây
  token_budget: 120000            # ngữ cảnh phình mỗi lượt dừng ở đây
  wall_clock_s: 180               # cả lần chạy, không phải khoảng giữa các bước
  sql_row_limit: 5000
  sql_timeout_ms: 15000
  max_repeated_failures: 3
```

### `protocol`, không phải tên nhà cung cấp

`protocol` nói cách dựng yêu cầu; `base_url` nói gửi đi đâu. llama.cpp, vLLM,
Ollama, OpenRouter, Together và OpenAI đều nói giao thức thứ nhất, nên chúng
đi chung một nhánh mã. Không có danh sách "nhà cung cấp được hỗ trợ" nào để
bạn phải lo mình vắng mặt trong đó.

### Bốn giới hạn là bốn kiểu hỏng khác nhau

| | bắt được |
|---|---|
| `max_steps` | mô hình lặp qua lại giữa hai công cụ |
| `token_budget` | ngữ cảnh phình ra mỗi lượt cho tới lúc tốn kém |
| `wall_clock_s` | nhà cung cấp nhận kết nối rồi im lặng |
| `max_repeated_failures` | cùng một câu truy vấn hỏng, chạy lại với bí danh mới |

`wall_clock_s` chặn **cả lần chạy**. Một giới hạn chỉ kiểm giữa các bước thì
không dừng nổi một bước không bao giờ kết thúc — mà nhìn từ bên trong, một máy
chủ mô hình bị kẹt trông đúng như thế.

### `max_output_tokens` với mô hình reasoning

Phần suy nghĩ và phần trả lời của một mô hình reasoning dùng chung một hạn
mức. Đặt vừa đủ cho câu trả lời thì mô hình có thể tiêu sạch hạn mức ấy vào
việc nghĩ, rồi trả về `content` rỗng — Quarry báo đó là `MODEL_SAID_NOTHING`
chứ không báo thành công với câu trả lời trắng, và nêu rõ mô hình nào cùng lý
do dừng, để biết ngay phải sửa gì.

Cách sửa là nâng giá trị này lên. 4096 thì thừa cho câu trả lời và thiếu cho
phần nghĩ; cấu hình mẫu để 16384 cho mô hình reasoning và để thấp hơn cho mô
hình còn lại.

### `timeout_s` là ngân sách của nhà cung cấp, không phải của lần chạy

600 giây trông vô lý bên cạnh đồng hồ 180 giây. Đó là mức kiên nhẫn của HTTP
client với một mô hình **nguội**, phải nạp hàng chục GB trọng số trước token
đầu tiên. Cái bảo vệ người dùng là giới hạn của chính lần chạy; con số này chỉ
để socket khỏi chờ mãi mãi.

## Biến môi trường

| Biến | Bắt buộc | Dùng làm gì |
|---|---|---|
| `DATABASE_URL` | có | Postgres của riêng Quarry — lần chạy, phê duyệt, chỉ mục cấu trúc |
| `QUARRY_JWT_SECRET` | có | 32+ byte ngẫu nhiên. Không có mặc định: khoá ký mặc định là khoá ai cũng có |
| `QUARRY_ENCRYPTION_KEY` | có | base64 của đúng 32 byte, để mã hoá thông tin đăng nhập nguồn |
| `QUARRY_BIND` | không | mặc định `0.0.0.0:8080` |
| `QUARRY_CONFIG` | không | mặc định `config.yaml` |
| `QUARRY_WEB_DIR` | không | mặc định `web/dist`; không có thì API chạy một mình |
| `QUARRY_ALLOW_REGISTRATION` | không | mặc định `true`; đặt `false` khi cả nhóm đã có tài khoản |
| `QUARRY_LOG` | không | mặc định `info`; nhận bộ lọc kiểu `RUST_LOG` |

```bash
export QUARRY_JWT_SECRET="$(openssl rand -hex 32)"
export QUARRY_ENCRYPTION_KEY="$(openssl rand -base64 32)"
```

**Đổi `QUARRY_ENCRYPTION_KEY` làm thông tin đăng nhập nguồn hiện có trở nên
không đọc được.** Chúng được mã hoá *bằng* khoá đó, không phải dẫn xuất *từ*
nó. Sau khi đổi khoá thì nhập lại; những thứ khác không ảnh hưởng.

## Nguồn dữ liệu

Khai trong giao diện, không khai trong tệp này, vì nguồn mang thông tin đăng
nhập và thuộc về từng workspace. Hình dạng mà API nhận:

```json
{"name": "Analytics", "config": {"kind": "postgres", "url": "postgres://readonly@db/analytics"}}
{"name": "Exports",   "config": {"kind": "files", "root": "/data/retail"}}
```

`kind` nằm **bên trong** `config` và gắn nhãn cho nó. Một chỗ duy nhất, nên
một yêu cầu không thể vừa tự nhận là nguồn Postgres vừa mang cấu hình tệp.

### Hãy cấp cho Quarry một tài khoản CSDL chỉ đọc

Hàng rào chặn thao tác ghi trước khi nó được gửi đi. Quyền chỉ đọc chặn thao
tác ghi *vẫn* được gửi — qua một lỗi trong Quarry, hoặc qua một connector
không đi qua sandbox. Hai biện pháp độc lập, và đó chính là ý đồ:

```sql
CREATE USER quarry_ro WITH PASSWORD '...';
GRANT CONNECT ON DATABASE analytics TO quarry_ro;
GRANT USAGE ON SCHEMA public TO quarry_ro;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO quarry_ro;
```

Nếu bạn dùng luồng phê duyệt cho thao tác ghi, luồng ấy cần tài khoản riêng
với đúng những quyền hẹp mà các thao tác đó đòi hỏi — không phải tài khoản
này.
