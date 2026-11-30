#!/bin/bash
# Render a loopback-only Xray XHTTP sidecar config for v2node-rust.
set -euo pipefail

XHTTP_PORT=10002
API_PORT=10085
INBOUND_TAG=xhttp-in
XHTTP_PATH=/xhttp
MODE=stream-up
OUTPUT=/etc/xray/config.json
DECRYPTION_FILE=""
TLS_CERT=""
TLS_KEY=""

usage() {
    cat <<EOF
用法: $0 [选项]

生成仅监听 127.0.0.1 的 Xray XHTTP sidecar 配置；用户/outbound/路由由 Rust
通过 gRPC 同步，配置中不写静态用户，也不向面板上报。

默认 stream-up，并通过 TLS/H2 回源（Cloudflare 命名 Tunnel 必须
http2Origin: true）。仅本地实验才可省略 --tls-cert/--tls-key 使用明文。

选项:
  --xhttp-port PORT        XHTTP 回环端口（默认 $XHTTP_PORT）
  --api-port PORT          gRPC API 回环端口（默认 $API_PORT）
  --inbound-tag TAG        XHTTP inbound tag（默认 $INBOUND_TAG）
  --path PATH              XHTTP 路径（默认 $XHTTP_PATH）
  --mode MODE              stream-up（默认）或 packet-up（兼容/实验）
  --tls-cert FILE          TLS 证书（启用 H2 回源时必填）
  --tls-key FILE           TLS 私钥（启用 H2 回源时必填）
  --decryption-file FILE   服务端 decryption 串文件（不传则为 none）
  --out FILE               输出文件（默认 $OUTPUT，权限 0600）
  -h, --help               显示帮助
EOF
}

die() {
    echo "错误：$*" >&2
    exit 1
}

while [ $# -gt 0 ]; do
    case "$1" in
        --xhttp-port) XHTTP_PORT=${2:-}; shift 2 ;;
        --api-port) API_PORT=${2:-}; shift 2 ;;
        --inbound-tag) INBOUND_TAG=${2:-}; shift 2 ;;
        --path) XHTTP_PATH=${2:-}; shift 2 ;;
        --mode) MODE=${2:-}; shift 2 ;;
        --tls-cert) TLS_CERT=${2:-}; shift 2 ;;
        --tls-key) TLS_KEY=${2:-}; shift 2 ;;
        --decryption-file) DECRYPTION_FILE=${2:-}; shift 2 ;;
        --out) OUTPUT=${2:-}; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "未知参数：$1" ;;
    esac
done

for port in "$XHTTP_PORT" "$API_PORT"; do
    case "$port" in
        ''|*[!0-9]*) die "端口必须是数字：$port" ;;
    esac
    [ "$port" -ge 1 ] && [ "$port" -le 65535 ] || die "端口越界：$port"
done
[ "$XHTTP_PORT" != "$API_PORT" ] || die "XHTTP 与 API 端口不能相同"
case "$MODE" in
    stream-up|packet-up) ;;
    *) die "mode 仅支持 stream-up 或 packet-up" ;;
esac
if [ -n "$TLS_CERT" ] || [ -n "$TLS_KEY" ]; then
    [ -n "$TLS_CERT" ] && [ -n "$TLS_KEY" ] || die "TLS 证书与私钥必须同时提供"
    [ -f "$TLS_CERT" ] || die "TLS 证书不存在：$TLS_CERT"
    [ -f "$TLS_KEY" ] || die "TLS 私钥不存在：$TLS_KEY"
elif [ "$MODE" = "stream-up" ]; then
    echo "警告：stream-up 经 Cloudflare 需要 TLS/H2 回源；未提供 TLS 证书时仅用于本地实验" >&2
fi
case "$XHTTP_PATH" in
    /*) ;;
    *) die "path 必须以 / 开头" ;;
esac
case "$XHTTP_PATH" in
    *[\"\\[:space:]]*) die "path 含非法字符" ;;
esac
case "$INBOUND_TAG" in
    ''|*[!A-Za-z0-9_.:-]*) die "inbound tag 含非法字符" ;;
esac

decryption="none"
if [ -n "$DECRYPTION_FILE" ]; then
    [ -f "$DECRYPTION_FILE" ] || die "decryption 文件不存在：$DECRYPTION_FILE"
    decryption=$(tr -d '\r\n' < "$DECRYPTION_FILE")
    [ -n "$decryption" ] || die "decryption 文件为空"
fi

json_escape() {
    printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}
decryption_json=$(json_escape "$decryption")
tag_json=$(json_escape "$INBOUND_TAG")
path_json=$(json_escape "$XHTTP_PATH")
if [ -n "$TLS_CERT" ]; then
    tls_cert_json=$(json_escape "$TLS_CERT")
    tls_key_json=$(json_escape "$TLS_KEY")
    security_json='"security": "tls", "tlsSettings": {"certificates": [{"certificateFile": "'"$tls_cert_json"'", "keyFile": "'"$tls_key_json"'"}], "alpn": ["h2"]},'
else
    security_json='"security": "none",'
fi

output_dir=$(dirname "$OUTPUT")
mkdir -p "$output_dir" || die "无法创建输出目录：$output_dir"
tmp=$(mktemp "${OUTPUT}.XXXXXX.json") || die "无法创建临时文件"
trap 'rm -f "$tmp"' EXIT
umask 077

cat > "$tmp" <<EOF
{
  "log": {"loglevel": "warning"},
  "api": {"tag": "api", "services": ["HandlerService", "RoutingService"]},
  "inbounds": [
    {
      "tag": "api",
      "listen": "127.0.0.1",
      "port": $API_PORT,
      "protocol": "tunnel",
      "settings": {"rewriteAddress": "127.0.0.1"}
    },
    {
      "tag": "$tag_json",
      "listen": "127.0.0.1",
      "port": $XHTTP_PORT,
      "protocol": "vless",
      "settings": {"clients": [], "decryption": "$decryption_json"},
      "streamSettings": {
        "network": "xhttp",
        $security_json
        "xhttpSettings": {"path": "$path_json", "mode": "$MODE"}
      }
    }
  ],
  "outbounds": [{"tag": "direct", "protocol": "freedom"}],
  "routing": {"rules": [
    {"type": "field", "inboundTag": ["api"], "outboundTag": "api"}
  ]}
}
EOF

if command -v xray >/dev/null 2>&1; then
    xray run -test -config "$tmp" >/dev/null 2>&1 || die "Xray 配置校验失败"
fi

chmod 600 "$tmp"
mv -f "$tmp" "$OUTPUT"
trap - EXIT
echo "已生成：$OUTPUT（仅回环，权限 0600）"
echo "XHTTP=127.0.0.1:$XHTTP_PORT API=127.0.0.1:$API_PORT path=$XHTTP_PATH mode=$MODE tag=$INBOUND_TAG tls=$([ -n "$TLS_CERT" ] && echo h2 || echo none)"
