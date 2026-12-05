# 五步上手 MioBridge

截图来自隔离的浏览器回归环境，使用示例服务器和订阅数据；真实部署显示你的服务器名称、域名和代理节点。

## 1. 安装

```sh
curl -fsSL https://github.com/imal1/MioBridge/releases/latest/download/install.sh -o install.sh
sh install.sh
miobridge doctor
```

安装器准备依赖并启动控制台。主控可同时作为本机服务器，也可以使用 `--no-local-node` 只汇总远端来源。安装完成后在服务器上初始化管理员账号。

## 2. 打开控制台并登录

在服务器上，以运行 Dashboard 的系统用户执行 `miobridge auth init`，输入管理员账号并两次输入密码。运行 `miobridge dashboard url` 查看地址，通过 HTTPS 打开控制台，使用刚设置的账号密码登录。直接打开管理页面时，登录后会回到该页面。忘记密码时执行 `miobridge auth reset-password`。

![桌面端输入测试账号和密码](images/quickstart-login.png)

![手机端输入测试账号和密码](images/quickstart-login-mobile.png)

旧安装先执行 `miobridge upgrade`。使用 Nginx Basic Auth 的站点，先验证应用登录，再切换代理认证。[切换与回退步骤](DEPLOYMENT.md#从旧-nginx-basic-auth-升级)

## 3. 添加订阅来源

如果你已有提供明文节点链接、Base64 订阅或 Clash YAML 的上游 HTTP(S) 地址，打开「管理 → 外部订阅源 → 添加外部源」，填写名称和地址并保存。使用自有服务器时，打开「管理 → 服务器 → 添加服务器」，填写主机和 SSH 凭据。名称和地域标签可选。确认预检结果和指纹后，默认自动安装 Agent、检测协议内核、纳管并生成。没有协议内核时选择安装 sing-box/Xray/V2Ray；已有本机来源也可跳过添加远端。

![添加服务器](images/quickstart-add-server.png)

## 4. 检查订阅生成

在「订阅」首页点击「生成订阅」。要单独刷新某个来源，在该来源卡片点击「更新」。外部订阅源页面可查看每个来源的刷新结果、节点数和缓存状态。点击首页的「任务历史」查看生成记录，或在「管理 → 高级」中调整定时策略。节点数突降时，先查看差异，再决定是否强制发布。

## 5. 导入客户端

在主控服务器运行以下命令，将示例地址替换为客户端能访问的公网 HTTPS 地址。

```sh
miobridge config set app.public_base_url https://subscriptions.example.com
```

在订阅页复制 `/clash.yaml` 地址、扫描二维码或用导入按钮添加到 Clash/mihomo 客户端，也可运行 `miobridge subscription url --qr`。新安装的链接包含独立订阅令牌，请不要公开分享。

后续问题见 [FAQ](FAQ.zh-CN.md)、[部署指南](DEPLOYMENT.md) 和 [故障排查](../TROUBLESHOOTING.zh-CN.md)。
