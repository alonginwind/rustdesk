# X11 虚拟屏（HDMI-A-1）分辨率说明

在一台没有插显示器的 HDMI 口上造出 3072x1920 的"虚拟大屏"，供 RustDesk 远程使用。
涉及文件：`setup_x11_virtual_display.sh`（grub + xrandr）、`x11-virtual-hdmi.desktop`（登录自启）。

## 原理：为什么 grub + xrandr 两段配合

内核 DRM 在**探测阶段**（probe）就会校验模式合法性。HDMI 口没有真实 sink 时
`has_hdmi_sink=false`、`max_tmds_clock=0`，`intel_hdmi` 落到 165MHz 兜底上限：

```
3072 × 1920 × 30Hz = 177MHz > 165MHz   ← 连零消隐都超，数学上无解
```

因此任何高速率模式（含 `video=HDMI-A-1:3072x1920@30e` 这种内核参数写法）都会被
`drm_mode_prune_invalid` 在 probe 阶段剪掉。而 `xrandr --newmode/--addmode` 走的是
**commit 阶段**，不做该校验 —— 这就是"两段配合"的原因：

1. **grub 段**（root，一次性）：`video=HDMI-A-1:e` 只负责把连接器强制点亮，
   拿到 1024x768/800x600/848x480/640x480 兜底模式；
2. **xrandr 段**（会话用户，每次登录）：补上 3072x1920、2560x1440 两条真模式。

## xrandr 模式名的硬约束

- RustDesk 被控切分辨率下发的是 `xrandr --output <name> --mode <W>x<H>`，
  xrandr 按**模式名字符串精确匹配**（无按尺寸回落），所以模式名必须是纯
  `3072x1920` / `2560x1440`，不能带 `_30.00` 之类的后缀。
- RustDesk 菜单里的分辨率列表来自 `xrandr --query` 解析，模式名带后缀同样
  解析不出来（尺寸后必须紧跟空白）。名字对了，菜单自动出现，无需改 RustDesk 代码。
- 实际刷新率：3072x1920 档 ≈ 32.47Hz，2560x1440 档 ≈ 57.49Hz（由时序决定，
  与脚本注释写的名义值略有出入）。

## 两套命名空间

| 内核（/sys/class/drm） | xrandr 输出名 |
|---|---|
| eDP-1 | eDP-1-1 |
| DP-1 / DP-2 | DP-1-1 / DP-1-2 |
| HDMI-A-1 / HDMI-A-2 | HDMI-1-1 / HDMI-1-2 |

规则：X 侧去掉类型字母（HDMI-A→HDMI）再补一段编号。内核名查 `/sys/class/drm/`，
X 名必须用 xrandr 验证，不能互串（`video=HDMI-1-1:e` 不匹配任何连接器；
`--addmode HDMI-A-1` 报 cannot find output）。

## 部署与生命周期

```bash
sudo ./setup_x11_virtual_display.sh     # 一次性：写 grub（幂等，重复跑安全）
cp x11-virtual-hdmi.desktop ~/.config/autostart/   # 每次登录自启
```

- grub 守卫按 `video=HDMI-A-1:e` 是否存在判断，已配置后 autostart 里全程**不需要 root**。
- `--newmode/--addmode` 不跨 X 会话：注销/重启后模式消失，autostart 负责重新补。
- desktop 的 `Exec` 路径必须真实存在；输出重定向到 `/tmp/virtual-hdmi.log` 排障。
- 若 grub 从未配置过就放进 autostart，脚本里的 `sudo` 无终端可用会失败 —— 必须先手动跑第 1 步。

## 只在虚拟屏显示（可选）

脚本结尾加一条**单命令**完成切换（拆开会有中间态）：

```bash
xrandr --output HDMI-1-1 --mode 3072x1920 --output eDP-1-1 --off
```

- 效果：本机内置屏熄灭，桌面只存在于虚拟屏 —— 远程可见可操作，本机黑屏。
- 恢复内置屏：`xrandr --output eDP-1-1 --auto --output HDMI-1-1 --off`；
  终极退路是注销/重启（mutter 恢复默认布局）。
- 不要用 GNOME"显示器设置"做这件事：mutter 在登录时先于 autostart 应用
  monitors.xml，那时新模式尚不存在；且 mutter 重算布局会压掉 xrandr 的配置。
  xrandr 是最后说话的一方。

## 排障速查

| 现象 | 检查 |
|---|---|
| 菜单点 3072x1920 没反应 | `xrandr --query` 看模式名是否纯 `WxH`（带后缀则 `--mode` 精确匹配失败且静默） |
| 连接器 disconnected | `/proc/cmdline` 是否有 `video=HDMI-A-1:e`；grub 是否 update 过 |
| 只有低分辨率 | grub 已点亮但 xrandr 段没跑（看 autostart 日志） |
| 远程黑屏/黑边 | 是否有残留 `--scale/--fb` transform：`xrandr --output HDMI-1-1 --scale 1x1` |
| 登录后脚本没跑 | `~/.config/autostart/` 是否有 desktop 文件、Exec 路径是否存在、`/tmp/virtual-hdmi.log` 内容 |
