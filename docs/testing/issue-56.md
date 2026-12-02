# Dashboard #56 实测记录

[验收需求 #56](https://github.com/imal1/MioBridge/issues/56) · [管理员登录 #54](https://github.com/imal1/MioBridge/issues/54) · [外部订阅源 #57](https://github.com/imal1/MioBridge/issues/57)

## 改前首屏

基线来自 `808855552b71a11b807fd4eae1a598721f3f4444` 的独立临时检出。该检出使用自己的锁定依赖，通过 `bun run e2e:prepare` 构建，由 `packages/e2e` 的 Playwright `webServer` 启动本机 Dashboard。浏览器使用中文、上海时区和基线夹具。桌面为 1440 × 900，手机为 390 × 844，图片均截取首屏。

| 入口 | 桌面 | 手机 |
| --- | --- | --- |
| 未登录时打开 `/` | [登录](../images/issue-56/before-login-desktop.png) | [登录](../images/issue-56/before-login-mobile.png) |
| 登录后默认进入 `/` | [总览](../images/issue-56/before-home-desktop.png) | [总览](../images/issue-56/before-home-mobile.png) |
| `/subscription` | [订阅](../images/issue-56/before-subscription-desktop.png) | [订阅](../images/issue-56/before-subscription-mobile.png) |
| `/nodes`，原服务器管理入口 | [服务器](../images/issue-56/before-nodes-desktop.png) | [服务器](../images/issue-56/before-nodes-mobile.png) |

旧版没有独立的 `/manage` 页面。手机总览的 `clash.yaml` 下载按钮左边缘为 515.25 CSS px，宽 41.75 px，位于 390 px 视口外。改后回归用例逐个检查复制、二维码、预览、下载操作的左右边缘。

## 改后首屏

截图来自专用的 `127.0.0.1:45656` Dashboard。每种尺寸均从空白浏览器会话打开 `/`，截取登录页，使用 E2E 管理员账号登录，等待首页显示「订阅可用」且复制按钮可用，再从一级导航打开「管理」。手机使用 Pixel 7 浏览器模拟，截图按 CSS 像素导出，与基线尺寸一致。

| 页面 | 桌面 1440 × 900 | 手机 390 × 844 |
| --- | --- | --- |
| 登录 `/` | [登录首屏](../images/issue-56/after-login-desktop.png) | [登录首屏](../images/issue-56/after-login-mobile.png) |
| 订阅首页 `/` | [订阅首屏](../images/issue-56/after-home-desktop.png) | [订阅首屏](../images/issue-56/after-home-mobile.png) |
| 管理 `/manage` | [管理首屏](../images/issue-56/after-manage-desktop.png) | [管理首屏](../images/issue-56/after-manage-mobile.png) |

## 旅程实测

| 旅程与入口 | 桌面 | 手机 | 核对结果 |
| --- | --- | --- | --- |
| 首页 `/` → 选择格式 → 复制订阅地址 | 通过 | 通过 | 默认 Clash / mihomo。三次剪贴板回读分别匹配 `clash.yaml`、`subscription.txt` 和 `raw.txt` 的完整 URL。四个操作均处于视口宽度内。 |
| 首页 → 管理 `/manage` → 外部订阅源 `/sources` → 添加外部源 → 保存 | 通过 | 通过 | 刷新后「旅程测试源」仍为「已启用」，显示 `feed.example.test`，页面卡片未展示测试令牌。此旅程验证来源保存与回读，上游抓取及生成另由 #57 覆盖。 |
| 首页 → 管理 → 服务器 `/nodes` → 上海边缘节点 `/nodes/node-ready` → Agent → 开始体检 | 通过 | 通过 | 停止夹具节点的 Agent 后，列表显示「心跳中断」。进入详情并刷新后仍显示同一节点。体检报告标出「公开健康接口不可达」和「服务未运行」。 |

修复详情页的相对 API 路径后，重新执行 `bun run e2e:prepare`。在新构建上运行下方用例，桌面和手机共 10 项通过（38.4 秒）。除三条旅程外，两种尺寸均验证了更新失败时仍可复制旧订阅并进入对应任务日志，以及首次未生成时复制按钮禁用、添加来源和手动生成入口可达。

## 复跑旅程

在仓库根目录执行。截图服务和旅程测试分别占用独立端口，Playwright 每个用例开始时重置本地夹具。示例使用本机 Chrome。

```bash
bun run e2e:prepare
MIOBRIDGE_E2E_BASE_URL=http://127.0.0.1:45657 MIOBRIDGE_E2E_CHROME=1 \
  bun run --cwd packages/e2e test tests/dashboard/subscription-journeys.spec.ts
```
