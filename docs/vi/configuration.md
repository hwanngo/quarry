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

## Mô hình có thể là một lệnh, không phải một URL

`protocol: cli` biến mô hình thành một chương trình trên máy này. Quarry ghi
prompt vào stdin của nó và đọc câu trả lời từ stdout.

```yaml
models:
  - name: claude-cli
    protocol: cli
    model: haiku
    tool_support: json_prompt
    context_window: 200000
    max_output_tokens: 8192
    timeout_s: 180
    cli:
      command: claude
      args: ["-p", "--output-format", "json", "--model", "{model}"]
      format: claude_json
      env: ["PATH", "HOME", "USER"]
```

**Lý do nó tồn tại là thông tin đăng nhập, không phải cách truyền.** Một CLI
đã đăng nhập sẵn có thể trả lời mà không cần API key nào trong môi trường của
Quarry — điều duy nhất mà hai protocol HTTP không làm được.

**Cái giá phải trả.** Không stream token — một lần chạy `-p` trả về đúng một
lần, ở cuối, nên câu trả lời hiện ra cùng lúc thay vì gõ dần từng chữ. Không
gọi tool kiểu native, nên `tool_support` buộc phải là `json_prompt`; `native`
bị từ chối ngay lúc nạp chứ không để thất bại ở bước đầu của mọi lần chạy. Mỗi
lệnh gọi là một lần sinh tiến trình. Và một prompt cố định rất lớn: `claude -p`
tự nạp system prompt cùng định nghĩa tool của nó, nên một câu hỏi một dòng đo
được **28.614 token đầu vào** ở đây, so với khoảng 40 cho cùng câu hỏi qua
HTTP. Với subscription thì phần đó đã bao gồm; tính theo token thì không.

### Các định dạng

| `format` | Đọc gì | Cho ra gì |
|---|---|---|
| `claude_json` | `--output-format json` của Claude Code | câu trả lời, số token thật, chi phí do CLI tự báo, mô hình đã chạy |
| `text` | toàn bộ stdout | chỉ câu trả lời; token là ước lượng |

`text` chạy với mọi chương trình. `codex exec` là một ví dụ: không có `--json`
thì nó đưa tiến trình ra stderr và chỉ in tin nhắn cuối ra stdout. Cố ý
**không** có `codex_json` — schema sự kiện của nó không nhất quán giữa các
nguồn tài liệu, và một parser viết từ bài blog về công cụ chưa ai chạy là một
món nợ khoác áo tính năng.

Trên đường `text` không ai đếm token, nên usage được ước lượng bốn byte một
token. Báo số 0 sẽ tệ hơn: số 0 bị đọc là "miễn phí" ở mọi chỗ phía sau, và
một số 0 sai trong ngân sách là cách một hạn mức chi tiêu thôi hạn mức.

### Điều gì giam giữ tiến trình đó

Một backend mô hình biết sinh tiến trình là thứ nguy hiểm nhất trong mã nguồn
này. Ba thứ gặp nhau ở đó: một prompt chứa dữ liệu kinh doanh của người dùng,
một môi trường chứa mật khẩu cơ sở dữ liệu và khoá ký, và một lệnh có thể là
một coding agent có kết nối mạng.

- **Không có shell.** Chương trình được chạy trực tiếp, nên cú pháp shell
  trong câu hỏi chỉ là chữ. `; rm -rf /` trong câu hỏi là một chuỗi đi tới mô
  hình, không đi đâu khác.
- **Prompt đi qua stdin, không bao giờ qua tham số.** Tham số thì ai cũng đọc
  được bằng `ps`, và một câu hỏi bắt đầu bằng `--` sẽ bị hiểu thành cờ.
- **Môi trường bị xoá sạch,** rồi `cli.env` nói rõ cái gì được đưa lại.
  `DATABASE_URL`, `QUARRY_JWT_SECRET` và `QUARRY_ENCRYPTION_KEY` bị từ chối
  ngay cả khi bạn liệt kê chúng: cấu hình sẽ không nạp được, vì một lỗi đánh
  máy trong danh sách cho phép không nên đủ để gửi khoá giải mã tới một API
  bên ngoài.
- **Thư mục làm việc tạm,** không phải của server. Trỏ một coding agent vào
  chính bản checkout của deployment thì nó sửa được cái đang chạy nó.
- **`timeout_s` giết tiến trình,** và `cli.max_output_bytes` chặn stdout, nên
  một chương trình in không ngừng không kéo bộ nhớ server đi theo.
- **`offline_only` đòi `cli.local: true`.** Một lệnh chạy trên máy này; nó làm
  gì với prompt sau đó thì từ đây không thấy được, nên chính nó phải khai.
  `claude -p` gọi ra một API và không được phép thoả mãn lời hứa rằng không dữ
  liệu nào rời khỏi máy.

Chỉ `{model}` được nội suy vào tham số, và chỉ từ cấu hình. Không có gì người
dùng gõ và không có gì mô hình sinh ra trở thành tham số.

### Chạy trong container

```yaml
      docker:
        image: quarry/claude-cli:1
        network: bridge      # `none` cắt mạng mọi CLI phải gọi API
        memory: 512m
        cpus: "1.0"
        read_only: true      # mặc định
        mounts: ["/opt/creds:/creds:ro"]
```

Các biến trong danh sách cho phép được truyền dạng `-e NAME`, tức chuyển giá
trị từ môi trường của Quarry — không bao giờ `-e NAME=value`, vì cách đó ghi
khoá vào dòng lệnh mà `ps` đọc được.

Cần biết trước khi dùng: **tính cô lập và lý do dùng CLI kéo nhau về hai
phía.** Mục đích thường là một thông tin đăng nhập nằm ở `~/.claude` chứ không
phải trong biến môi trường, và mount chỗ đó vào container là trao cho container
cái đăng nhập của bạn. Nếu bạn chỉ có API key, `protocol: openai` hoặc
`anthropic` đơn giản và an toàn hơn.

### Kiểm tra một cái

```bash
just models        # có những gì, và cái nào trả lời được
just cli-doctor    # chạy CLI với đúng những biến Quarry sẽ truyền
just model-ask claude-cli "có bao nhiêu đơn hàng?"
```

`just cli-doctor` dành cho sự cố tốn thời gian nhất: một lệnh trả lời được
trong shell của bạn nhưng chết khi làm service, vì gateway đưa cho nó một môi
trường đã xoá sạch. `claude` tìm thông tin đăng nhập qua `USER` và không có nó
thì thoát 1 với dòng "Not logged in", trong khi stderr trống trơn — nên chỉ
nhìn mã thoát thì không biết gì. Quarry báo cả hai luồng chính vì lẽ đó.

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
