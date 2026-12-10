# Triển khai

Một image duy nhất: API, tác nhân và gói web trong cùng một tiến trình, trên
cùng một cổng. Một bản cài tại chỗ không nên cần thêm reverse proxy, một
container thứ hai và một chính sách CORS chỉ để hiện được màn hình đăng nhập.

## Docker Compose

```bash
cp config.example.yaml config.yaml
```

```bash
QUARRY_JWT_SECRET=$(openssl rand -hex 32) QUARRY_ENCRYPTION_KEY=$(openssl rand -base64 32) docker compose up -d
```

Cả hai biến đều khai `:?` trong `compose.yaml`, nên thiếu một cái là cả stack
dừng kèm thông báo, chứ không khởi động với một khoá mà ai cũng đoán được.

Mô hình cố tình không nằm trong compose. Quarry nói chuyện với bất kỳ endpoint
nào tương thích OpenAI hoặc Anthropic mà `config.yaml` chỉ tới; gói kèm một mô
hình sẽ làm image phình to và biến lựa chọn của bạn thành lựa chọn của chúng
tôi.

Để với tới mô hình chạy trên máy host từ bên trong container:

```yaml
base_url: http://host.docker.internal:11435/v1
```

## Kubernetes

```bash
kubectl create secret generic quarry \
  --from-literal=database-url='postgres://quarry:...@postgres/quarry' \
  --from-literal=jwt-secret="$(openssl rand -hex 32)" \
  --from-literal=encryption-key="$(openssl rand -base64 32)"
```

```bash
helm install quarry ./deploy/helm -f my-values.yaml
```

Chart không nhận thông tin bí mật nào qua values — một tệp values rồi sẽ nằm
trong git, mà ba thứ đó là chìa khoá của cả toà nhà.

### Những chỗ trong chart là quyết định, không phải mẫu dán sẵn

**Liveness và readiness khác nhau là có chủ ý.** Liveness hỏi tiến trình còn
sống không; readiness hỏi có với tới cơ sở dữ liệu không. Một cú chớp của cơ
sở dữ liệu nên khiến pod bị rút khỏi Service, chứ không nên khiến nó khởi động
lại: khởi động lại không sửa được cơ sở dữ liệu của người khác, mà lại làm mất
những câu trả lời đang dở.

**`terminationGracePeriodSeconds: 60`.** Một câu trả lời đang truyền kéo dài
tới 40 giây. Mức mặc định 30 sẽ cắt ngang câu của người dùng ở mỗi lần triển
khai.

**Phần annotation của Ingress không phải để trang trí.** Với mức mặc định 60
giây, câu trả lời của một mô hình nội bộ bị cắt cụt; còn nếu bật buffering,
câu trả lời "đang truyền" sẽ về một cục ở cuối — tức là bằng không truyền.

**`readOnlyRootFilesystem: true`** kèm một `emptyDir` ở `/tmp`, vì DuckDB đổ
tạm ra đó khi câu truy vấn lớn hơn bộ nhớ. Một tiến trình đang giữ thông tin
đăng nhập cơ sở dữ liệu thì không nên ghi đè được lên chính tệp thực thi của
nó.

**Mặc định một replica.** Quarry không giữ trạng thái và nhân bản tốt, nhưng
mỗi replica giữ pool kết nối riêng tới cơ sở dữ liệu *của bạn*. Tăng số
replica thì tăng cả giới hạn kết nối của cơ sở dữ liệu ấy.

## Postgres

Cần PostgreSQL 17 có pgvector. Migration chạy lúc khởi động.

Đây là cơ sở dữ liệu của riêng Quarry — lần chạy, phê duyệt, người dùng, chỉ
mục cấu trúc. Nó không phải cơ sở dữ liệu đang được phân tích, và không nên
dùng chung.

## Reverse proxy

Nếu bạn đặt một cái ở phía trước, SSE cần:

```nginx
proxy_buffering off;
proxy_read_timeout 600s;
proxy_set_header Connection '';
proxy_http_version 1.1;
```

Thiếu dòng đầu thì câu trả lời về một cục ở cuối. Thiếu dòng thứ hai thì câu
trả lời của mô hình nội bộ bị cắt. Cả hai đều hiện ra dưới dạng "chạy máy
mình thì được, qua proxy thì không".

## Sao lưu

`pg_dump` cơ sở dữ liệu của Quarry. Nó giữ lịch sử các lần chạy, các phê
duyệt, chú thích cấu trúc dữ liệu và phản hồi — chỉ mục cấu trúc thì dựng lại
được, phần còn lại thì không.

Giữ `QUARRY_ENCRYPTION_KEY` cùng với kế hoạch sao lưu, ở một nơi *không* phải
chỗ để bản sao lưu: thông tin đăng nhập nguồn trong bản dump là bản mã, và một
bản dump không có khoá sẽ khôi phục ra một Quarry mà các nguồn của nó không
kết nối được.
