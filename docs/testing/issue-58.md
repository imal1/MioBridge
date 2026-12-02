# Dashboard 组件迁移清单（#58）

## 页面与交互

| 入口 | 原控件或行为 | 迁移后的位置与组件 |
| --- | --- | --- |
| 登录、订阅首页、一级导航 | 登录表单、订阅地址选择、二维码、客户端导入、桌面与手机导航 | 分别由 #54、#56 负责。#58 提供首页和帮助页调用的 `ConvertModal`、`WelcomeGuide` 等共享组件。外部源管理由 #57 负责。 |
| `/manage/status` | 按钮、自绘产物表、状态标签、刷新失败和文件预览 | `Dashboard` 使用 `Button`、`Table`、`Badge`、`Alert`、`Dialog` 和 `Terminal`。三种产物仍分别支持校验、预览、复制 URL 和下载。 |
| `/manage/jobs`、`/manage/policy` | 历史任务行、重试、强制发布、定时开关与策略字段 | `subscription.tsx` 使用 `Table`、`Button` 和确认 `Dialog`。`policy.tsx` 使用 `Checkbox`、`Label`、`Input` 和 `Select`，分别保存启用状态与策略草稿。 |
| `/config` | 配置分组、字段类型、变更标志、校验及恢复确认 | `config.tsx` 使用 `Tabs`、`Card`、`Label`、`Input`、`Checkbox`、`Select`、`Badge`、`Alert` 和 `Dialog`。保留配置草稿、差异及一次原子保存。 |
| `/api-docs` | 接口列表、可展开操作、复制和 cURL 代码块 | `api-docs.tsx` 使用 `Card`、`Button`、方法徽标及 `Terminal`。接口 URL 和 cURL 均可单独复制。 |
| `/logs` | 日志来源、组件、级别与文本筛选，原始日志预览 | `logs.tsx` 使用 `Input`、`Select`、`Button`、`Alert` 和 `Terminal`。复制、下载与自动刷新保留原始文本。 |
| `/nodes`、`/nodes/:nodeId` | 搜索筛选、可点击的行、页签、任务进度、删除和强制删除 | `nodes.tsx` 使用可聚焦的服务器链接、`Table`、`Tabs`、`Button`、`Badge`、`Progress`、`Dialog` 和 `Task`。任务展开后可查看已收到的 SSE 步骤。详情 URL 支持重新加载。 |
| 服务器设置与体检 | SSH 信息、预检、纳管范围、订阅出口、诊断报告与迁移确认 | `AddNodeForm` 使用 `Task` 展示预检结果和部署进度。`KernelDetectionDialog`、`NodeProxyDialog` 使用共享表单控件。`NodeMaintenancePanel` 使用 `Terminal` 展示可复制的体检报告，服务迁移由 `Dialog` 确认。 |
| 帮助、版本与临时转换 | 引导按钮、Agent 版本操作、可编辑原始订阅文本、只读 Monaco YAML | `WelcomeGuide` 和 `AgentVersions` 使用共享操作控件。`ConvertModal` 使用 `Textarea` 输入及 `Terminal` 输出 Clash YAML，支持复制与清空。 |
| 跨页面状态 | 各页独立错误框、空表、加载提示和状态颜色 | `Alert`、状态文本、`Badge` 和共享 `QueryBoundary`。表单错误关联到对应字段，对话框支持键盘关闭，焦点与状态使用 Botanical Garden 主题变量。 |

## 组件来源与静态部署

`packages/frontend/src/components/ai-elements/` 收录 Vercel AI Elements 的 Task、Terminal 和 Apache 2.0 许可证。适配了项目 Button、Radix Collapsible、主题变量、中文标签和兼容 HTTP 部署的复制逻辑。组件及 ANSI 渲染器随 Vite 构建打包，由 CLI 从静态目录提供。转换结果原本以只读模式显示，因此移除了 Monaco 和编辑器 CDN 加载路径。配置字段仍可编辑，订阅二维码仍在浏览器本地生成。[官方组件源码](https://github.com/vercel/ai-elements/tree/ca8be600bfd01b3131f9bf6134b51602a71f4374/packages/elements/src)

## 浏览器验证

使用 CLI 的 Dashboard 静态服务和隔离的回环测试数据。桌面视口为 1440 × 900，手机视口为 390 × 844。

| 场景 | 核验结果 |
| --- | --- |
| 桌面日志 | 日志来源、组件、级别、关键词、复制和导出与只读输出在同一页面。[截图](../images/issue-58/logs-desktop.png) |
| 键盘操作部署任务 | 创建测试部署后，聚焦任务按钮并按 Enter，`aria-expanded` 变为 `true`，步骤可见。[截图](../images/issue-58/task-keyboard.png) |
| 手机深色配置 | 方向键从「应用」切到「网络」。页面宽度与视口均为 390 px。Esc 关闭恢复确认框后焦点回到「恢复 last-good」。[截图](../images/issue-58/config-mobile-dark.png) |
