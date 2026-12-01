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
BRIDGE_PORT=""
TRUSTED_XFF_MARKER=""
GATEWAY=0

usage() {
    cat <<EOF
用法: $0 [选项]

生成仅监听 127.0.0.1 的 Xray XHTTP sidecar 配置，不向面板上报。

默认模式下用户/outbound/路由由 Rust 通过 gRPC 同步，配置中不写静态用户。
--bridge-port 启用 Xray VLESS fallback 模式：Xray 不认证用户，而是把完整
VLESS 请求（Rust 负责解密）连同 PROXY v2 真实 IP 交给 Rust Bridge；此时
必须同时配置 Rust 节点 bridge.fallback=true。

默认 stream-up，并通过 TLS/H2 回源（Cloudflare 命名 Tunnel 必须
http2Origin: true）。仅本地实验才可省略 --tls-cert/--tls-key 使用明文。

选项:
  --xhttp-port PORT        XHTTP 回环端口（默认 $XHTTP_PORT）
  --api-port PORT          gRPC API 回环端口（默认 $API_PORT）
  --inbound-tag TAG        XHTTP inbound tag（默认 $INBOUND_TAG）
  --path PATH              XHTTP 路径（默认 $XHTTP_PATH）
  --mode MODE              stream-up（默认）或 packet-up（兼容/实验）
  --bridge-port PORT       启用 fallback 桥接；Xray 将 VLESS + PROXY v2 交给 Rust
  --gateway                本地 H2 网关模式：Xray 只监听 H2C，TLS 由 xhttp_gateway 终止
  --trusted-xff-marker N   fallback 模式信任的 marker；网关模式必填
  --tls-cert FILE          TLS 证书（非 gateway 模式启用 H2 回源时必填）
  --tls-key FILE           TLS 私钥（非 gateway 模式启用 H2 回源时必填）
  --decryption-file FILE   默认模式的服务端 decryption 串文件（不传则为 none）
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
        --bridge-port) BRIDGE_PORT=${2:-}; shift 2 ;;
        --gateway) GATEWAY=1; shift ;;
        --trusted-xff-marker) TRUSTED_XFF_MARKER=${2:-}; shift 2 ;;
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
if [ -n "$BRIDGE_PORT" ]; then
    case "$BRIDGE_PORT" in
        ''|*[!0-9]*) die "bridge 端口必须是数字：$BRIDGE_PORT" ;;
    esac
    [ "$BRIDGE_PORT" -ge 1 ] && [ "$BRIDGE_PORT" -le 65535 ] || die "bridge 端口越界：$BRIDGE_PORT"
    [ "$BRIDGE_PORT" != "$XHTTP_PORT" ] && [ "$BRIDGE_PORT" != "$API_PORT" ] || die "bridge 端口不能与 XHTTP/API 相同"
    [ -z "$DECRYPTION_FILE" ] || die "fallback 模式由 Rust 解密，不能同时使用 --decryption-file"
fi
[ "$XHTTP_PORT" != "$API_PORT" ] || die "XHTTP 与 API 端口不能相同"
case "$MODE" in
    stream-up|packet-up) ;;
    *) die "mode 仅支持 stream-up 或 packet-up" ;;
esac
if [ -n "$TRUSTED_XFF_MARKER" ]; then
    case "$TRUSTED_XFF_MARKER" in
        ''|*[!A-Za-z0-9-]*) die "trusted-xff-marker 必须是 HTTP 头 token" ;;
    esac
    [ -n "$BRIDGE_PORT" ] || die "--trusted-xff-marker 仅用于 --bridge-port fallback 模式"
elif [ -n "$BRIDGE_PORT" ]; then
    echo "警告：fallback 模式未配置 --trusted-xff-marker，真实 IP 只能依赖回环地址；生产不得如此" >&2
fi
if [ -n "$TLS_CERT" ] || [ -n "$TLS_KEY" ]; then
    [ -n "$TLS_CERT" ] && [ -n "$TLS_KEY" ] || die "TLS 证书与私钥必须同时提供"
    [ -f "$TLS_CERT" ] || die "TLS 证书不存在：$TLS_CERT"
    [ -f "$TLS_KEY" ] || die "TLS 私钥不存在：$TLS_KEY"
elif [ "$MODE" = "stream-up" ] && [ "$GATEWAY" != 1 ]; then
    echo "警告：stream-up 经 Cloudflare 需要 TLS/H2 回源；未提供 TLS 证书时仅用于本地实验" >&2
fi
if [ "$GATEWAY" = 1 ]; then
    [ -n "$BRIDGE_PORT" ] || die "--gateway 必须与 --bridge-port 一起使用"
    [ -z "$TLS_CERT" ] || die "--gateway 模式下 Xray 使用 H2C，TLS 由 xhttp_gateway 终止"
    [ -n "$TRUSTED_XFF_MARKER" ] || die "--gateway 模式必须提供 --trusted-xff-marker"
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
if [ -n "$BRIDGE_PORT" ]; then
    settings_json='"clients": [], "decryption": "none", "fallbacks": [{"dest": "127.0.0.1:'"$BRIDGE_PORT"'", "xver": 2}]'
else
    settings_json='"clients": [], "decryption": "'"$decryption_json"'"'
fi
if [ -n "$TRUSTED_XFF_MARKER" ]; then
    marker_json=$(json_escape "$TRUSTED_XFF_MARKER")
    sockopt_json='"sockopt": {"trustedXForwardedFor": ["'"$marker_json"'"]},'
else
    sockopt_json=""
fi
if [ "$GATEWAY" = 1 ]; then
    security_json='"security": "none",'
elif [ -n "$TLS_CERT" ]; then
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
      "settings": {$settings_json},
      "streamSettings": {
        "network": "xhttp",
        $security_json
        $sockopt_json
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
bridge_out=""
[ -z "$BRIDGE_PORT" ] || bridge_out=" bridge=127.0.0.1:$BRIDGE_PORT mark=$TRUSTED_XFF_MARKER"
gateway_out=""
[ "$GATEWAY" = 1 ] && gateway_out=" gateway=h2c"
echo "XHTTP=127.0.0.1:$XHTTP_PORT API=127.0.0.1:$API_PORT path=$XHTTP_PATH mode=$MODE tag=$INBOUND_TAG tls=$([ -n "$TLS_CERT" ] && echo h2 || echo none)$bridge_out$gateway_out"
