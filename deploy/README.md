# 在 Linux 服务器上部署 Jitter

目标：把发行包里的 `jitter` 二进制跑成常驻服务，内网同事用浏览器访问，
端口自己定，访问密码按需开启。

## 一、最快路径（systemd）

```bash
# 1. 把发行包、校验文件和 deploy 目录传到服务器（脚本与配置不在 zip 里）
scp jitter-linux-x64.zip jitter-linux-x64.zip.sha256 you@server:/tmp/
scp -r deploy you@server:/tmp/jitter-deploy

# 2. 校验并安装（端口 8080 按需改；脚本会强制校验 SHA-256）
ssh you@server
cd /tmp
sudo bash jitter-deploy/install-linux.sh /tmp/jitter-linux-x64.zip 8080

# 3. 内网访问
#    http://<服务器内网IP>:8080
```

脚本做的事：校验 SHA-256、解压到 `/opt/jitter`、建 `jitter` 账号、装 `/etc/systemd/system/jitter.service`、
数据放 `/var/lib/jitter/app.db`、启动并等待健康检查通过后打印访问地址。重复执行只更新二进制，不动数据；
启动/健康检查失败会打印最近日志并返回非 0。

手工方式等价于：

```bash
sudo useradd --system --home-dir /opt/jitter --shell /usr/sbin/nologin jitter
sudo install -d -o jitter -g jitter /opt/jitter /var/lib/jitter
sudo install -o jitter -g jitter -m 0755 jitter /opt/jitter/jitter
sudo cp deploy/jitter.service /etc/systemd/system/jitter.service   # 改里面的 --port
sudo install -o jitter -g jitter -m 0644 deploy/jitter.config.server.json /opt/jitter/jitter.config.json
sudo systemctl daemon-reload && sudo systemctl enable --now jitter
journalctl -u jitter -f
```

## 一·五、命令行管理（start / stop / restart / status）

不想用 systemd、或者只是想临时在服务器上跑一会儿，用这一组命令：

```bash
jitter start --port 8080 --host 0.0.0.0   # 后台启动（脱离终端，日志写 <db 同级>/logs/console.log）
jitter status                              # 在跑吗？pid / 端口 / 版本 / 已运行多久 / 数据库
jitter restart                             # 重启（同一个端口，新 pid）
jitter stop                                # 停止（优雅关停，等在途请求收尾）
```

退出码：`status` 在运行返回 0、未运行返回 3（方便脚本判断）；其余成功 0、失败非 0。

几处需要知道的行为：

- **`start` 会在后台拉起真正的工作进程然后自己退出**。它先把参数原样传给子进程，再轮询
  `/api/health` 直到就绪（最多 25 秒）才报成功；起不来会把 `logs/console.log` 的最后几行打出来。
- **`stop` / `restart` 不是在外部 kill**，而是通过本机控制请求让正在运行的进程自己收尾：
  它最清楚自己的端口、数据库和启动参数，重启时由它拉起替代进程（复用既有的单实例交接）。
- 这条本地控制通道有两道闸：**只接受本机来源（回环，或绑定具体地址时的本机监听地址）**，
  且必须带**运行时文件里的 nonce**。
  Unix 上运行时文件权限是 `0600`，所以能 `stop` 你的人等价于「能读到你这个用户文件的人」
  （或 root）——与直接 `kill` 的权限面相当。
- **`start` 会等待健康检查**；如果你的 shell 捕获了输出（`$(jitter start)` 这类），
  Linux 上正常返回，**Windows 上守护进程会继承输出管道导致命令挂住**——Windows 请用
  `Start-Process` / 任务计划程序 / 托盘，别用捕获输出的方式调 `start`。
- **已经用 systemd 托管时，不要用 `jitter stop/restart`**：进程退出后 systemd 会
  `Restart=always` 把它拉起来，看起来像「停不掉」。那种场景用
  `systemctl stop|restart jitter`；`jitter status` 仍然可用（它只是读状态）。

## 二、端口怎么定

优先级：`--port` > `PORT` 环境变量 > `jitter.config.json` 的 `port` > 默认 3000。

```bash
/opt/jitter/jitter --port 8080 --host 0.0.0.0    # 推荐：systemd 的 ExecStart 里写死
PORT=8080 /opt/jitter/jitter                     # 容器里常用
```

两条注意：

- **显式写 `--port` 时端口冲突会直接启动失败**，不会自动顺延。服务器上「悄悄换了个端口」
  是最难排查的故障，配置档里也把 `autoIncrementPort` 关掉了。
- 想监听 80 这类 < 1024 的端口，需要 `AmbientCapabilities=CAP_NET_BIND_SERVICE`；
  更省事的做法是跑 8080，前面放反向代理。

## 三、防火墙

```bash
# firewalld：只放行办公网段
sudo firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address=10.0.0.0/8 port port=8080 protocol=tcp accept'
sudo firewall-cmd --reload

# ufw
sudo ufw allow from 10.0.0.0/8 to any port 8080 proto tcp
```

内网不是安全边界：能随便访问这个端口的人，在没开访问密码时就能改任务、读日志、
通过「退出应用」把服务停掉。共享使用请开启访问密码。

## 四、访问密码

首次开启密码保护只允许本机操作，避免局域网里别人抢先设置密码把你锁在外面：

- 本机桌面版直接打开网页 → **设置 → 访问密码 → 开启密码保护**；
- 服务器（监听 0.0.0.0）先建立 SSH 端口转发，再在本机浏览器打开：

  ```bash
  ssh -L 8080:127.0.0.1:8080 you@server
  # 然后在你自己电脑上访问 http://127.0.0.1:8080 → 设置 → 访问密码
  ```

设一个至少 8 位的密码；开启后内网其他设备就可以正常用密码登录了。

Docker 等无法走 SSH 隧道首次配置的场景，可在服务器 shell 里设置后重启服务：

```bash
read -rsp '访问密码: ' JITTER_PW; echo
printf '%s\n' "$JITTER_PW" | docker compose exec -T jitter /app/jitter auth set --db /app/data/app.db --password-stdin
unset JITTER_PW
docker compose restart jitter
```

- 密码以 **Argon2id 哈希**存在数据库里（`$argon2id$v=19$m=19456,t=2,p=1$...`），不可逆，
  库被拷走也拿不到原密码。
- 登录后下发 HttpOnly + SameSite=Strict 的会话 Cookie，**30 天滑动有效**：
  同浏览器同 IP 连续使用不用再输，每次使用自动续期。
- 会话与会话 IP 绑定（`bindSessionToIp`）：换机器或换 IP 要重新输。
- 忘记密码：`jitter auth reset --db /var/lib/jitter/app.db`，只清密码与登录状态，
  任务/日志/看板全部保留。最后手段才是删 `app.db`（连同数据一起没）。

关闭密码后行为与以前完全一致，不需要任何额外操作。

### 页面上的停止与重启

「设置 → 退出」里有两个按钮：

- **重启 Jitter**：服务端拉起新进程后退出旧进程，页面会自动轮询并在新实例就绪后刷新
  （正常几秒；30 秒没回来会提示去查日志）。
- **退出 Jitter**：只停不重启。跑在 systemd / Docker 下时，外部管理会把它再拉起来。

页面上的重启与命令行 `jitter restart` 是同一套机制。

## 五、Docker

```bash
JITTER_PORT=8080 docker compose up -d --build
# 访问 http://<服务器IP>:8080
```

数据在 `jitter-data` 卷里。容器内外监听端口一致，均由 `JITTER_PORT` 控制（默认 3000）；
改端口时 Host 校验与实际监听端口保持一致。
注意：容器里不要在网页上点「检查更新」——新二进制会被写进容器临时层，重建即丢失；
升级请重新 `docker compose build`。

## 六、反向代理（可选，要 TLS 时）

```nginx
location / {
  proxy_pass http://127.0.0.1:8080;
  proxy_set_header Host $http_host;            # 原样透传浏览器的 Host（标准 HTTPS 不带端口）
  proxy_set_header X-Forwarded-For $remote_addr;
  proxy_set_header X-Forwarded-Proto $scheme;
  proxy_http_version 1.1;
  proxy_set_header Connection '';              # 让 SSE 走长连接
  proxy_buffering off;                         # /api/runtime/events 是 SSE
}
```

配套改 `jitter.config.json`：

```json
{ "trustProxy": true, "cookieSecure": true, "allowedHosts": ["jitter.corp.example.com"] }
```

- `trustProxy=true` 时允许标准 HTTPS/HTTP 端口（Host 不带端口或带 443/80）；配置了
  `allowedHosts` 后也允许反代使用自定义外部端口。直连时仍要求 Host 端口等于实际监听端口。
- `Host` 请原样透传；Origin 校验按协议区分默认端口（HTTPS 443 / HTTP 80）。
- `trustProxy` 只有在内网、且只有反代能连到本服务时才能开，否则任何客户端都能伪造来源 IP，
  IP 绑定就失效了。
- `cookieSecure` 只在 HTTPS 下开，否则浏览器不会回传 Cookie。

## 七、升级与排障

```bash
# 升级：换二进制 + 重启（数据不动）
sudo systemctl stop jitter
sudo install -o jitter -g jitter -m 0755 ./jitter /opt/jitter/jitter
sudo systemctl start jitter

# 看日志
journalctl -u jitter -n 200 --no-pager
ls /var/lib/jitter/logs        # 按天轮转的运行日志

# 探针：只读检查，不占端口、不抢单实例锁
sudo -u jitter /opt/jitter/jitter probe --db /var/lib/jitter/app.db
```

服务器上**不建议**用网页里的「检查更新」：它会下载新二进制替换正在运行的程序并重启进程，
出问题时排查成本比手工升级高得多。升级就按上面的手工流程做，需要回退时换回旧二进制即可
（数据库只加表不改版本，旧版本程序可以正常打开新库）。
