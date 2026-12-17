#!/usr/bin/env bash
# Jitter Linux 服务器安装脚本（systemd 部署）。
#
# 用法（需要 root）：
#   sudo ./deploy/install-linux.sh /path/to/jitter-linux-x64.zip 8080
#
# 做的事情：
#   1. 校验发行包 SHA-256
#   2. 解压发行包到 /opt/jitter
#   3. 建 jitter 账号与 /var/lib/jitter 数据目录
#   4. 装 systemd 服务（端口写进 ExecStart）
#   5. 启动并等待健康检查通过后打印内网访问地址
#
# 幂等：重复执行只更新二进制，不动数据库。
# 卸载：systemctl disable --now jitter && rm -rf /opt/jitter /var/lib/jitter /etc/systemd/system/jitter.service
set -euo pipefail

ZIP="${1:-}"
PORT="${2:-8080}"
INSTALL_DIR=/opt/jitter
DATA_DIR=/var/lib/jitter
SERVICE=/etc/systemd/system/jitter.service

if [[ -z "$ZIP" || ! -f "$ZIP" ]]; then
  echo "用法：sudo $0 <jitter-linux-x64.zip> [端口]" >&2
  exit 2
fi

if [[ "$(id -u)" -ne 0 ]]; then
  echo "请用 root（或 sudo）执行" >&2
  exit 2
fi

if ! command -v unzip >/dev/null 2>&1; then
  echo "缺少 unzip，请先安装（如 apt install unzip）" >&2
  exit 2
fi

SHA_FILE="${ZIP}.sha256"
if [[ ! -f "$SHA_FILE" ]]; then
  echo "缺少校验文件：$SHA_FILE（请把发行包和对应 .sha256 一起下载/上传）" >&2
  exit 1
fi
EXPECTED_SHA=$(awk 'NR==1 {print $1}' "$SHA_FILE" | tr -d '\r' | tr 'A-F' 'a-f')
if [[ ! "$EXPECTED_SHA" =~ ^[0-9a-f]{64}$ ]]; then
  echo "校验文件格式不正确：$SHA_FILE" >&2
  exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA=$(sha256sum "$ZIP" | awk '{print $1}')
else
  ACTUAL_SHA=$(shasum -a 256 "$ZIP" | awk '{print $1}')
fi
if [[ "$EXPECTED_SHA" != "$ACTUAL_SHA" ]]; then
  echo "SHA-256 校验失败：$ZIP" >&2
  echo "  期望：$EXPECTED_SHA" >&2
  echo "  实际：$ACTUAL_SHA" >&2
  exit 1
fi

# 专用账号：不能用 root 跑常驻服务。
if ! id jitter >/dev/null 2>&1; then
  useradd --system --home-dir "$INSTALL_DIR" --shell /usr/sbin/nologin jitter
fi

install -d -o jitter -g jitter "$INSTALL_DIR" "$DATA_DIR"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
unzip -q "$ZIP" -d "$TMP"
BIN=$(find "$TMP" -maxdepth 2 -type f -name jitter | head -n1)
if [[ -z "$BIN" ]]; then
  echo "压缩包里没有 jitter 可执行文件" >&2
  exit 1
fi

# 先停服务再换二进制，避免「文本文件忙」。
systemctl stop jitter 2>/dev/null || true
install -o jitter -g jitter -m 0755 "$BIN" "$INSTALL_DIR/jitter"

# 数据目录保持不变；只补一份服务端配置档（端口仍以 ExecStart 为准）。
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ ! -f "$INSTALL_DIR/jitter.config.json" && -f "$SCRIPT_DIR/jitter.config.server.json" ]]; then
  install -o jitter -g jitter -m 0644 "$SCRIPT_DIR/jitter.config.server.json" \
    "$INSTALL_DIR/jitter.config.json"
fi

cat >"$SERVICE" <<EOF
[Unit]
Description=Jitter 定时请求服务
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=jitter
Group=jitter
WorkingDirectory=$INSTALL_DIR
ExecStart=$INSTALL_DIR/jitter --port $PORT --host 0.0.0.0
Environment=JITTER_DB_PATH=$DATA_DIR/app.db
Environment=XDG_CONFIG_HOME=$DATA_DIR
Restart=always
RestartSec=3
StateDirectory=jitter
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=$DATA_DIR

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable jitter >/dev/null
# 启动失败也继续走下面的健康检查流程，由它打印日志并返回非 0。
systemctl restart jitter || true

# 等待服务真正就绪：systemd 显示 active 且 /api/health 能返回才算成功。
# 端口占用、依赖缺失等启动失败必须让脚本返回非 0，不能只 sleep 1 秒就报成功。
HEALTHY=0
for _ in $(seq 1 25); do
  if systemctl is-active --quiet jitter; then
    if command -v curl >/dev/null 2>&1; then
      if curl -fsS --max-time 1 "http://127.0.0.1:$PORT/api/health" >/dev/null 2>&1; then
        HEALTHY=1
        break
      fi
    elif command -v wget >/dev/null 2>&1; then
      if wget -q -T 1 -O /dev/null "http://127.0.0.1:$PORT/api/health" >/dev/null 2>&1; then
        HEALTHY=1
        break
      fi
    else
      HEALTHY=1
      break
    fi
  fi
  sleep 1
done
if [[ "$HEALTHY" -ne 1 ]]; then
  echo "Jitter 服务启动失败或健康检查超时。最近日志：" >&2
  systemctl --no-pager --lines=20 status jitter >&2 || true
  journalctl -u jitter -n 30 --no-pager >&2 || true
  exit 1
fi
systemctl --no-pager --lines=5 status jitter || true

echo
echo "已安装。访问地址（在内网里换成这台机器的 IP）："
for ip in $(hostname -I 2>/dev/null); do
  echo "  http://$ip:$PORT"
done
echo
echo "首次打开和以前一样，不需要密码。首次开启访问密码只允许本机操作："
echo "  SSH 转发后在浏览器里设置，或在服务器上执行 jitter auth set --password-stdin（见 deploy/README.md）。"
echo "忘记密码：systemctl stop jitter && sudo -u jitter /opt/jitter/jitter auth reset --db /var/lib/jitter/app.db && systemctl start jitter"
