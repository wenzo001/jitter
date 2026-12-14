#!/usr/bin/env bash
# Jitter Linux 服务器安装脚本（systemd 部署）。
#
# 用法（需要 root）：
#   sudo ./deploy/install-linux.sh /path/to/jitter-linux-x64.zip 8080
#
# 做的事情：
#   1. 解压发行包到 /opt/jitter
#   2. 建 jitter 账号与 /var/lib/jitter 数据目录
#   3. 装 systemd 服务（端口写进 ExecStart）
#   4. 启动并打印内网访问地址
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
systemctl restart jitter
sleep 1
systemctl --no-pager --lines=5 status jitter || true

echo
echo "已安装。访问地址（在内网里换成这台机器的 IP）："
for ip in $(hostname -I 2>/dev/null); do
  echo "  http://$ip:$PORT"
done
echo
echo "首次打开和以前一样，不需要密码。想启用访问密码：设置 → 访问密码。"
echo "忘记密码：systemctl stop jitter && sudo -u jitter /opt/jitter/jitter auth reset --db /var/lib/jitter/app.db && systemctl start jitter"
