# MioBridge 自托管部署

主控和 Agent 使用 Linux x64/arm64 的校验发布二进制。服务器不需要 Bun 或 Node.js。Vercel 只适合 [Dashboard 静态预览](VERCEL-PREVIEW.md)。

## 安装和首次登录

```sh
curl -fsSL https://github.com/imal1/MioBridge/releases/latest/download/install.sh -o install.sh
sh install.sh
miobridge auth init
miobridge dashboard url
```

安装器默认准备依赖、启动 Dashboard。`--no-start` 跳过启动；`--no-local-node` 只做主控；`--help` 列出安装选项。普通用户需要 systemd 用户服务及 Linger；非交互安装会尝试启用，失败时打印修复命令。root 默认安装到 `~/.local/bin` 并链接 `/usr/local/bin/miobridge`。普通用户可同意将 PATH 写入 `~/.profile`。

用运行 Dashboard 的系统用户执行 `auth init`，按提示输入账号、密码并确认。浏览器打开控制台的 HTTPS 地址，用该账号登录。`~/.config/miobridge/auth.yaml` 权限为 0600，保存加盐的 scrypt 密码哈希及独立的管理员和订阅令牌。浏览器会话有效期为 24 小时，Cookie 带 HttpOnly、SameSite=Strict，在 HTTPS 下带 Secure。忘记密码时执行 `miobridge auth reset-password`，输入原账号及新密码。重置密码或轮换管理员令牌都会使已有会话失效。运维脚本可以继续使用 Bearer 管理员令牌。以下命令分别轮换两种令牌。

```sh
miobridge auth rotate
miobridge auth rotate --subscription
```

新安装默认保护订阅；旧安装沿用 `/clash.yaml` 的访问策略，控制台提示显式启用订阅保护。启用或轮换订阅令牌后，重新导入全部客户端。

## 网络与反向代理

- 控制台默认监听 3000/tcp。使用 HTTPS 反向代理时只向代理开放此端口。
- 子服务器 Agent 默认 3001/tcp，只需允许主控访问；请求使用 HMAC 验证。
- SSH 端口（默认 22）用于部署和诊断。协议内核端口按自身配置开放。
- 同时检查宿主机防火墙和云安全组，例如 `ufw allow 3000/tcp`，子服务器执行 `ufw allow from <主控IP> to any port 3001 proto tcp`。

为客户端配置实际可访问的公网地址：

```sh
miobridge config set app.public_base_url https://subscriptions.example.com
miobridge subscription url --qr
```

反向代理需保留 Host、转发 `/api/`、`/clash.yaml` 和 `/health`，关闭 SSE 缓冲并保留长连接。推荐的 Nginx 纯反代 `location /` 配置如下：

```nginx
location / {
    proxy_pass http://127.0.0.1:3000;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_buffering off;
    proxy_cache off;
    proxy_read_timeout 1h;
}
```

不要用 `root`/`alias` 直接托管前端目录，不要开启 `proxy_cache`，也不要单独拦截 `.html`/`.js`/`.css`；MioBridge 内置静态服务已为 HTML 返回防缓存响应头（含 `X-Accel-Expires: 0`），并为带内容哈希的静态资源返回 `immutable` 缓存头。公网地址变化即时生效。修改端口或底层网络超时后，按 `miobridge config set` 的提示运行 `miobridge dashboard restart`。不要把 `127.0.0.1` 或内网地址发给外网客户端。

若旧站点把 `directories.data_dir`（默认 `~/.config/miobridge/www`）直接作为静态根目录，升级前将 `/clash.yaml` 的请求转发给 Dashboard，使订阅令牌校验生效。撤下整个数据目录的静态映射，清除代理或 CDN 中缓存的旧文本订阅。通过公网域名确认 `/raw.txt` 和 `/subscription.txt` 均返回 404，再用 `miobridge subscription url` 打印的完整地址重新导入客户端。旧配置可以继续加载，`subscription.clash_filename` 的历史值会被忽略。

## 从旧 Nginx Basic Auth 升级

1. 备份当前 Dashboard 站点文件到 Nginx 加载目录之外，保留密码文件。升级期间保持旧 Basic Auth 生效。
2. 确认 HTTPS 站点把页面与 `/api/` 转发给同机 Dashboard。若旧站点返回临时页面，在旧认证保护下改为反向代理。使用回环地址连接后端，并在代理位置设置以下请求头。Nginx 用连接来源地址覆盖 `X-Real-IP`，Dashboard 仅从受信回环连接读取这个地址，按客户端 IP 限制登录尝试。修改后执行 `nginx -t`，成功后再重载该实例。

   ```nginx
   proxy_set_header Host $http_host;
   proxy_set_header X-Forwarded-Proto $scheme;
   proxy_set_header X-Real-IP $remote_addr;
   ```

3. 执行 `miobridge upgrade`。仅配置了令牌的安装需要以 Dashboard 系统用户执行 `miobridge auth init`。通过旧 Basic Auth 后，用新账号登录，在同一浏览器打开 `/api/status` 并确认返回 200。直连后端的匿名 `curl -i http://127.0.0.1:3000/api/status` 应返回 JSON 401。
4. 只移除 Dashboard 代理位置的 `auth_basic` 和 `auth_basic_user_file`。若继承了上层规则，在该位置设置 `auth_basic off;`。保留 TLS、反向代理和其他站点认证。运行 `nginx -t`，通过后重载。
5. 在新的无痕窗口打开站点，应直接看到 MioBridge 登录表单。匿名访问 `/` 返回 200，访问 `/api/status` 返回 JSON 401，两者均无 `WWW-Authenticate`。登录后管理接口返回 200。
6. 如需回退，恢复本站备份配置，执行 `nginx -t`，通过后重载该实例。用新的匿名请求确认首页返回 401，响应包含 `WWW-Authenticate: Basic`。

[隔离 Nginx 复验步骤与记录](testing/nginx-dashboard-auth.md)

## 添加服务器

填写主机、SSH 用户及凭据，执行预检并确认指纹。默认流程自动安装校验后的 Agent、检测协议内核、纳管并生成订阅。未发现内核时可选择安装 sing-box/Xray/V2Ray，也可稍后配置。服务器名称默认使用主机地址，地域标签可选，只影响客户端代理名称前缀。

root 凭据仅用于安装主控专用 SSH 公钥。主控验证密钥登录后保留 `ssh/id_ed25519`，不保存 root 密码；失败的临时凭据最多保留 30 分钟，后续可在服务器详情补充。普通用户需有相应服务和安装目录权限。

## 运维与恢复

```sh
miobridge doctor
miobridge status
miobridge nodes list
miobridge nodes diagnose <名称或ID前缀>
miobridge dashboard restart
miobridge logs --lines 100
miobridge upgrade
```

升级保留自定义模板，升级本机 Agent，并提示远端版本差异。Dashboard 可串行升级过期 Agent。`miobridge uninstall` 删除主控和本机 Agent 服务；`--purge` 同时删除配置和数据。移除本机档案时可选择卸载 Agent。

完整备份 `~/.config/miobridge`（包含 SSH 密钥、令牌、节点档案、最后成功来源及订阅）；不要公开这个备份。迁移时停止 Dashboard，复制目录并保持权限，再在新机启动。`nodes.yaml` 损坏时自动读取 `.bak` 并记录告警；应修复损坏主文件后再修改服务器档案。

更多见 [五步上手](QUICKSTART.zh-CN.md)、[FAQ](FAQ.zh-CN.md) 和 [故障排查](../TROUBLESHOOTING.zh-CN.md)。
