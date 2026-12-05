# 由 Linux CLI 托管静态控制台和同源 API

为使服务器可以只安装一个经过校验的发行包，项目将原先的前端服务端运行时移入 Linux CLI。CLI 同时提供 HTTP API 和随包发布的 Vite 静态资源，Core 通过 `MioBridgeCore` 暴露可独立运行的业务逻辑。因此即使移除控制台静态资源，`miobridge update` 和 `miobridge status` 仍可使用；CLI 升级则同时替换二进制和控制台。
