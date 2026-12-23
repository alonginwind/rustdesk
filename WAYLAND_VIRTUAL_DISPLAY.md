# Wayland 下虚拟 HDMI 高分辨率方案（EDID 固件 + VBT 补丁）

本机：ThinkPad（KBL / gen9），Ubuntu 22.04，内核 `5.15.0-208-generic`（此前为 204），`i915`（`CONFIG_DRM_I915=m`，不在 initramfs 中，根文件系统挂载后加载），GNOME 42.9 / mutter 42.9（Wayland 会话），无物理 HDMI sink。
目标：在 Wayland 下给空 HDMI 口提供超过内屏（eDP 1920x1080）的虚拟分辨率 `2560x1440@57.95 (300MHz)`、`3072x1920@36.96 (299.5MHz)`、`1920x1080@99.16 (300MHz)`、`1366x768@209.79 (300MHz)`，使内核模式表原生包含它们（mutter/DisplayConfig 可见可选）。

> 当前状态（2026-12-23）：`5.15.0-208-generic` 上已验证 `i915.vbt_firmware=vbt_nodual.bin` 补丁 VBT 路线可行，运行期注入 EDID 后 `HDMI-A-1/modes` 不再被 165MHz 剪掉。当前 3.3 脚本产物为 4 条 DTD 版 EDID（md5 `6eacbcbfebd6c2b9609c624cdaed934a`），DTD1 为 preferred `3072x1920`。若需重启后生效，按 3.3 重新生成安装、3.4 重新注入验证，并执行 3.5 持久化到 GRUB（否则重启后需重新运行期注入）。完整流程见第 3 节。

## 1. 原理链路

1. **强制点亮空连接器**：GRUB 里 `video=HDMI-A-1:e` 使 `connector->force = DRM_FORCE_ON`，`status=connected`。
2. **加载自定义 EDID**：运行时写 `/sys/module/drm/parameters/edid_firmware`（`echo -n "HDMI-A-1:edid/hdmi-virtual.bin"`），再 `echo off` → `echo on` 触发有效重探。
   - `status_store`（drm_sysfs.c）只在 `old_force != force` 或 `!force` 时才调用 `fill_modes`；已 force ON 时再写 `on` 是 no-op；写 `detect` 会清 force，转去真实 DDC 探测失败变 disconnected。
   - force 非 UNSPECIFIED 时 `drm_get_edid` 跳过 `drm_probe_ddc`，进入 `drm_do_get_edid` → `drm_get_override_edid` → `drm_load_edid_firmware`，日志可见 `Got external EDID base block and 1 extension from "edid/hdmi-virtual.bin"`。
3. **EDID 合规性**（VSDB）：接口字节 `0x14=0xA2`（HDMI-a），CEA 扩展含 HDMI VSDB `67 03 0c 00 10 00 00 3c`（Max_TMDS=300MHz），日志有 `HDMI: DVI dual 0, max TMDS clock 300000 kHz`，证明 VSDB 解析正常、不是 165MHz 的根因。
4. **真正卡点：VBT DP 双模假定**（5.15 `intel_hdmi.c` `intel_hdmi_dp_dual_mode_detect`）：
   - VBT 中 port B 的 child device `device_type=0x60D6`（`DEVICE_TYPE_DP_DUAL_MODE`），`dvo_port=DPB`，`aux_channel=0x10`；`intel_bios.c` `child_dev_is_dp_dual_mode()` 命中。
   - 无物理 sink 时 DDC 读 DP 双模寄存器 NAK（`DP dual mode HDMI ID: (err -6)`），条件 `has_edid && !connector->override_edid && intel_bios_is_port_dp_dual_mode()` 成立 → 假定 `TYPE1_DVI` → `dp_dual_mode.max_tmds_clock=165000`。
   - `hdmi_port_clock_limit()` 取 min 后为 165MHz → `intel_hdmi_mode_valid` 对 297/272MHz 返回 `MODE_CLOCK_HIGH`，`drm_mode_prune_invalid` 日志 `Not using 2560x1440 / 3072x1920 mode: CLOCK_HIGH`。
5. **`override_edid` 路走不通**：只有 debugfs `edid_override` 写成功才置 `connector->override_edid=true` 从而短路上述条件；本机 Secure Boot 触发 kernel lockdown `integrity`（`/sys/kernel/security/lockdown` = `none [integrity] confidentiality`），`fs/debugfs/file.c` 的 `debugfs_locked_down()` 拒绝所有非 0444 只读访问，写 `edid_override` 报 EPERM，日志 `Lockdown: sh: debugfs access is restricted`。（节点本身存在，0244 可读不可写，不是节点缺失。）
6. **VBT 补丁方案**：`i915.vbt_firmware=<file>`（`intel_opregion.c` `intel_load_vbt_firmware`，`request_firmware` 从 `/lib/firmware` 读取，`intel_bios_is_valid_vbt` 只校验 `$VBT` 签名与长度边界，不校验 checksum）在启动加载 i915 时用改过的 VBT 替代 OpRegion VBT。
   - 修改 port B child device（child[1]）`device_type`：`0x60D6 → 0x60D4`，即清掉 bit1 `DEVICE_TYPE_DIGITAL_OUTPUT`。
   - 为什么清 bit1 而不是 bit2（DP）：`child_dev_is_dp_dual_mode()` 掩码比较 `(devtype & 0x163F) == 0x16`，清 bit1 后为 `0x14` 不再命中；同时 `intel_bios_encoder_supports_dp/hdmi/dvi` 不看 bit1，保留 bit2 使 DP-1 与 HDMI-A-1 连接器创建均不受影响（清 bit2 会让 port B 变成纯 HDMI，DP-1 连接器消失，可能影响 USB-C DP alt mode）。
   - `has_edid` 等其余逻辑不变，重新探测时不再打印 `Assuming DP dual mode adaptor presence based on VBT`，TMDS 上限回到 min(source 300000, VSDB 300000)=300000，297/272MHz 通过。
   - `HDMI-A-2`（port C，child[2] `device_type=0x60D6`）同样被 VBT 标为双模，实测也被 165MHz 剪掉；本补丁只改 port B，未动 port C。

## 2. 现有产物与现场

| 文件/项 | 内容 |
|---|---|
| `/lib/firmware/edid/hdmi-virtual.bin` | 256 字节 4 DTD EDID（由 3.3 脚本生成），md5 `6eacbcbfebd6c2b9609c624cdaed934a`。DTD1 3072x1920@36.96（preferred，299.5MHz）、DTD2 2560x1440@57.95（300MHz）、DTD3 1920x1080@99.16（300MHz）、DTD4 1366x768@209.79（300MHz，手写 DTD；`cvt` 会将 1366 对齐为 1368 故不能走 `dtd_cvt`），DTD 内物理尺寸 384×240mm，base 像素尺寸 `base[21]=80`、`base[22]=45`（mutter 显示 `LIC 36"`），`b[108:126]` 已被 DTD4 占用故无 Monitor Name 描述符；Established Timings `21 02 00` 仍提供 1024x768@75/800x600@60/640x480@60；CEA HDMI VSDB 300MHz。若磁盘上现有文件 md5 不是该值（旧版生成物），按 3.3 重新生成并覆盖安装。 |
| `/tmp/vbt.bin` | 当前系统 VBT dump（`cat /sys/kernel/debug/dri/0/i915_vbt`，6144 字节；头内 `vbt_size=4517`，BDB 版本 228，child_dev_size 39，8 个 child device，末尾为填充零）。 |
| `/tmp/vbt-nodual.bin` | 打过补丁的 VBT，sha256 `301362de2127f2899173bedaf8d5533fababc0fe2bc46c426be2ae43419ca3d6`。仅 3 字节变化：`0x1a1: d6→d4`（port B device_type 低字节）；`0x1a: 53→55`（vbt checksum，前 4517 字节和仍为 0）。 |
| `/etc/default/grub` | 当前 `GRUB_CMDLINE_LINUX_DEFAULT="quiet splash video=HDMI-A-1:e i915.vbt_firmware=vbt_nodual.bin"`（参数已写入，需 `update-grub` 写入 `grub.cfg` 后重启生效）。 |
| `/lib/firmware/vbt_nodual.bin` | 已安装，sha256 `301362de2127f2899173bedaf8d5533fababc0fe2bc46c426be2ae43419ca3d6`。 |

VBT child device 解析摘要（文件偏移）：

| index | 偏移 | handle | device_type | dvo_port | 归属 |
|---|---|---|---|---|---|
| 0 | 0x178 | 0x0008 | 0x1806 | 0x0A (DPA) | port A / eDP |
| 1 | 0x19F | 0x0004 | 0x60D6 → 0x60D4 | 0x07 (DPB) | port B / HDMI-A-1（已打补丁） |
| 2 | 0x1C6 | 0x0040 | 0x60D6 | 0x08 (DPC) | port C / HDMI-A-2（未动） |

## 3. 完整生成与部署流程（待执行）

流程顺序（先补 VBT 并重启：VBT 只在启动加载 i915 时读取，必须重启才生效；重启后先验证 VBT 补丁已加载，再做 EDID）：
1. dump 并打 VBT 补丁、安装 VBT、改 GRUB 并重启（3.1）
2. 重启后先验证 VBT 双模补丁已生效（3.2）
3. 生成 `hdmi-virtual.bin` 并安装到 `/lib/firmware/edid/`（3.3）
4. 运行期注入 EDID 并验证模式表（3.4）
5. 验证通过后持久化 EDID 到 GRUB 并确认 mutter 模式（3.5）

以下命令中写 `/tmp` 可用普通用户；涉及 `/lib/firmware`、`/etc/default/grub`、`update-grub`、sysfs/debugfs 的操作需 root。

### 3.1 打 VBT 补丁、安装并重启

若 `/tmp/vbt.bin` 不存在，先从 debugfs 只读 dump（该文件 0444，lockdown 下允许读）：

```bash
cat /sys/kernel/debug/dri/0/i915_vbt > /tmp/vbt.bin
ls -l /tmp/vbt.bin   # 预期 6144 字节，开头 "$VBT SKYLAKE"
```

创建 `/tmp/patch_vbt.py`：解析 BDB block 2（`BDB_GENERAL_DEFINITIONS`）中的 child device 表，把 `dvo_port==PORT_B(7)` 且 `device_type==0x60D6` 的条目清 bit1（`0x60D6→0x60D4`），并重算 VBT checksum（前 `vbt_size` 字节和 %256==0）。

```python
#!/usr/bin/env python3
# 修补 VBT：清除 port B (HDMI-A-1) child device 的 DIGITAL_OUTPUT 位，
# 使 intel_bios.c child_dev_is_dp_dual_mode() 不再命中；重算 VBT 校验和。
import hashlib
import struct

src = '/tmp/vbt.bin'
dst = '/tmp/vbt-nodual.bin'

d = bytearray(open(src, 'rb').read())
assert d[0:4] == b'$VBT', 'not a VBT file'
vbt_size = struct.unpack_from('<H', d, 24)[0]
bdb_off = struct.unpack_from('<I', d, 28)[0]
bver, bhsz, bsz = struct.unpack_from('<HHH', d, bdb_off + 16)
print(f'VBT size={vbt_size} bdb_off={bdb_off:#x} BDB v{bver} hdr={bhsz} bdb_size={bsz}')

p, end, blk2 = bdb_off + bhsz, bdb_off + bsz, None
while p + 3 <= end:
    bid = d[p]
    bs = struct.unpack_from('<H', d, p + 1)[0]
    if bid == 0:
        break
    if bid == 2:  # BDB_GENERAL_DEFINITIONS
        blk2 = (p + 3, bs)
        break
    p += 3 + bs
assert blk2, 'BDB block 2 not found'

plen = blk2[1]
cds = d[blk2[0] + 4]  # child_dev_size（BDB 228 -> 39）
n = (plen - 5) // cds
print(f'block2 len={plen} child_dev_size={cds} children={n}')

patched = 0
for i in range(n):
    off = blk2[0] + 5 + i * cds
    dt, = struct.unpack_from('<H', d, off + 2)
    dvo = d[off + 16]
    if dt == 0x60D6 and dvo == 7:  # DEVICE_TYPE_DP_DUAL_MODE + PORT_B
        nd = dt & ~0x0002          # 清 DEVICE_TYPE_DIGITAL_OUTPUT (bit1)
        struct.pack_into('<H', d, off + 2, nd)
        print(f'patch child[{i}] @ {off:#x} dvo_port={dvo}: {dt:#06x} -> {nd:#06x}')
        patched += 1
assert patched == 1, f'expected 1 port B entry, patched {patched}'

s = sum(d[:vbt_size]) % 256
d[26] = (d[26] - s) & 0xff         # vbt_checksum 位于 header 偏移 26
assert sum(d[:vbt_size]) % 256 == 0

open(dst, 'wb').write(d)
print(f'wrote {dst} {len(d)} bytes sha256 {hashlib.sha256(d).hexdigest()}')
```

运行并校验：

```bash
python3 /tmp/patch_vbt.py
# 预期：patch child[1] @ 0x19f dvo_port=7: 0x60d6 -> 0x60d4
# 预期：wrote /tmp/vbt-nodual.bin 6144 bytes sha256 301362de2127f2899173bedaf8d5533fababc0fe2bc46c426be2ae43419ca3d6
cmp -l /tmp/vbt.bin /tmp/vbt-nodual.bin   # 预期仅 2 行（位置为 1-based 十进制、值为八进制）：27 123 125（0x1a: 0x53->0x55）、418 326 324（0x1a1: 0xd6->0xd4）
```

安装 VBT 补丁、改 GRUB 并重启：

```bash
install -m 0644 /tmp/vbt-nodual.bin /lib/firmware/vbt_nodual.bin
cp /tmp/vbt.bin /root/vbt-orig-backup.bin
sha256sum /lib/firmware/vbt_nodual.bin          # 301362de2127f2899173bedaf8d5533fababc0fe2bc46c426be2ae43419ca3d6
cp -a /etc/default/grub /etc/default/grub.bak.vbt
sed -i 's|^GRUB_CMDLINE_LINUX_DEFAULT=.*|GRUB_CMDLINE_LINUX_DEFAULT="quiet splash video=HDMI-A-1:e i915.vbt_firmware=vbt_nodual.bin"|' /etc/default/grub
grep '^GRUB_CMDLINE_LINUX_DEFAULT' /etc/default/grub
update-grub
reboot
```

因 i915 是模块且不在 initramfs 中（`lsinitramfs /boot/initrd.img-$(uname -r) | grep i915` 无输出），加载时根文件系统已挂载，`/lib/firmware/vbt_nodual.bin` 可直接被 `request_firmware` 读取，无需 initramfs hook。若 VBT 无效/缺失，`intel_load_vbt_firmware` 打印错误后回退 OpRegion 原 VBT。重启后先执行 3.2 验证，确认补丁已加载再继续。

### 3.2 重启后先验证 VBT 双模补丁生效

重启完成后先做这些检查，确认内核实实在用打补丁的 VBT，再谈 EDID 注入：

```bash
cat /proc/cmdline                                    # 应含 i915.vbt_firmware=vbt_nodual.bin
sudo cat /sys/module/i915/parameters/vbt_firmware     # 应输出 vbt_nodual.bin
sudo dmesg | grep -iE "VBT|vbt_firmware"             # 至少应有 Setting dangerous option vbt_firmware - tainting kernel
sudo sha256sum /sys/kernel/debug/dri/0/i915_vbt       # 当前内核加载的 VBT，应与 /lib/firmware/vbt_nodual.bin 一致
# 期望：301362de2127f2899173bedaf8d5533fababc0fe2bc46c426be2ae43419ca3d6
```

判据：
- `/proc/cmdline` 含参数、`vbt_firmware` 参数值为 `vbt_nodual.bin`、`dmesg` 出现 `Setting dangerous option vbt_firmware - tainting kernel`（说明 i915 已接收参数），且 `i915_vbt` 的 sha256 为 `301362de...`（不是原版 `006c923e...`）→ 补丁 VBT 已实际加载；
- **不要以 dmesg 没有 `Found valid VBT firmware` 判失败**：5.15 源码里该行和 `Invalid VBT firmware` 都是 `drm_dbg_kms`，默认日志级别不打印，需启动参数带 `drm.debug=0x1e` 才可见；同样 `drm_err` 的 `Requesting VBT firmware ... failed` 才会默认打印；
- 若 `i915_vbt` 的 sha256 仍为原版 `006c923e9dc88a748d23b3095cb95a66f9f50c2c362d9477a227c36f39f9dae2` → 补丁未加载（检查 `/lib/firmware/vbt_nodual.bin` 是否存在、文件名是否拼错、`grub.cfg` 参数是否真的传入），**先修好这一步再继续**；
- 双模判定的实际日志（`Assuming DP dual mode adaptor presence based on VBT` 是否消失）需要 `has_edid` 才会触发，在 3.4 注入 EDID 后一并确认。

### 3.3 生成 hdmi-virtual.bin（EDID 生成脚本）

EDID 结构：256 字节 = 128 字节 base block + 128 字节 CEA-861 扩展。`edid[0x14]=0xA2`（数字输入 HDMI-a）；CEA 扩展在偏移 `0x84` 放 HDMI VSDB `67 03 0c 00 10 00 00 3c`（OUI 00-0C-03，Max_TMDS=0x3c×5=300MHz）；base 四个描述符槽（偏移 54/72/90/108）依次为 DTD1 3072x1920@36.96（299.5MHz，preferred）、DTD2 2560x1440@57.95（300MHz）、DTD3 1920x1080@99.16（300MHz）、DTD4 1366x768@209.79（300MHz；`cvt` 会把 1366 宽度对齐成 1368，因此该模式改用手写 `dtd(30000, 1366, 426, 64, 286, 768, 30, 3, 3, 384, 240, False, True)`）。物理尺寸在 `edid[0x15]/edid[0x16]`（80cm×45cm）及 DTD 内 384×240mm。`b[108:126]` 原为 Monitor Name `DualVirtDisp`，现被 DTD4 覆盖，因此没有显示器名称描述符。Established Timings `b[35:38]=21 02 00` 保留 1024x768@75、800x600@60、640x480@60。

默认分辨率由 **preferred timing** 决定：`b[24]=0x0A` 置了 preferred 位（bit1），preferred 即第一个 DTD（槽位 54）。因此把 `3072x1920` 放 DTD1（原本是 `1920x1080`）即可让内核/mutter 在新配置下默认选它；注意若 GNOME 已有保存的 `~/.config/monitors.xml` 条目（按 connector+vendor+product+serial 匹配），会优先用保存的模式，不跟随 preferred。

创建 `/tmp/gen_virtual_edid.py`：

```python
#!/usr/bin/env python3
# 生成 256 字节虚拟 HDMI EDID：
#   DTD1 3072x1920@36.96 preferred (299.5MHz)
#   DTD2 2560x1440@57.95 (300MHz)
#   DTD3 1920x1080@99.16 (300MHz)
#   DTD4 1366x768@209.79 (300MHz; explicit timing, cvt aligns 1366 to 1368)
# CEA-861 扩展含 HDMI VSDB (Max_TMDS=300MHz)
import hashlib
import struct
import subprocess
import sys


def dtd(pclk_10khz, ha, hb, hfp, hsw, va, vb, vfp, vsw, hmm, vmm, hpos, vpos):
    b = bytearray(18)
    b[0] = pclk_10khz & 0xff
    b[1] = (pclk_10khz >> 8) & 0xff
    b[2] = ha & 0xff
    b[3] = hb & 0xff
    b[4] = (((ha >> 8) & 0xf) << 4) | ((hb >> 8) & 0xf)
    b[5] = va & 0xff
    b[6] = vb & 0xff
    b[7] = (((va >> 8) & 0xf) << 4) | ((vb >> 8) & 0xf)
    b[8] = hfp & 0xff
    b[9] = hsw & 0xff
    b[10] = ((vfp & 0xf) << 4) | (vsw & 0xf)
    b[11] = ((((hfp >> 8) & 3) << 6) | (((hsw >> 8) & 3) << 4) |
             (((vfp >> 4) & 3) << 2) | ((vsw >> 4) & 3))
    b[12] = hmm & 0xff
    b[13] = vmm & 0xff
    b[14] = (((hmm >> 8) & 0xf) << 4) | ((vmm >> 8) & 0xf)
    b[17] = 0x18 | (0x04 if vpos else 0) | (0x02 if hpos else 0)
    return bytes(b)


def dtd_cvt(ha, va, refresh, hmm, vmm):
    """Compute timing with system cvt (VESA CVT) and pack it with dtd()."""
    out = subprocess.run(
        ['cvt', str(ha), str(va), str(refresh)],
        check=True, capture_output=True, text=True).stdout
    line = next(l for l in out.splitlines() if l.startswith('Modeline '))
    tok = line.split()
    # Modeline "name" pclk hdisp hsync_start hsync_end htotal
    #          vdisp vsync_start vsync_end vtotal [+-]hsync [+-]vsync
    pclk_10khz = round(float(tok[2]) * 100)
    hdisp, hss, hse, htotal, vdisp, vss, vse, vtotal = map(int, tok[3:11])
    hpos = tok[11] == '+hsync'
    vpos = tok[12] == '+vsync'
    return dtd(pclk_10khz, hdisp, htotal - hdisp, hss - hdisp, hse - hss,
               vdisp, vtotal - vdisp, vss - vdisp, vse - vss,
               hmm, vmm, hpos, vpos)


def name_desc(s):
    t = s.encode()
    if len(t) < 13:
        t += b'\x0a'
    return b'\x00\x00\x00\xfc\x00' + t.ljust(13, b' ')


def make_base():
    b = bytearray(128)
    b[0:8] = b'\x00\xff\xff\xff\xff\xff\xff\x00'
    b[8:10] = b'\x31\x23'                  # PNP ID: LIC
    b[10:12] = struct.pack('<H', 1)        # product
    b[12:16] = struct.pack('<I', 1)        # serial
    b[16] = 1
    b[17] = 36                             # week 1, year 2026
    b[18] = 1
    b[19] = 4                              # EDID 1.4
    b[20] = 0xa2                           # digital, 8bpc, HDMI-a
    b[21] = 80                             # 80cm x 45cm -> LIC 36"
    b[22] = 45                             # 45cm（高）
    b[23] = 120                            # gamma 1.2
    b[24] = 0x0a                           # RGB + YCbCr 4:4:4, preferred timing
    b[25:35] = bytes.fromhex('ee91a3544c99260f5054')
    b[35:38] = bytes.fromhex('210200')
    b[38:54] = b'\x01\x01' * 8            # 8 个未用 standard timing
    b[54:72] = dtd_cvt(3072, 1920, 36.99, 384, 240)
    b[72:90] = dtd_cvt(2560, 1440, 58.01, 384, 240)
    b[90:108] = dtd_cvt(1920, 1080, 99.28, 384, 240)
    # 1366x768@~209.79: 300MHz, htotal 1792 (hfp 64, hsw 286), vtotal 798 (vfp 3, vsw 3)
    b[108:126] = dtd(30000, 1366, 426, 64, 286, 768, 30, 3, 3, 384, 240, False, True)
    b[126] = 1                             # 1 个扩展块
    b[127] = (-sum(b[:127])) & 0xff
    return bytes(b)


def make_cea():
    e = bytearray(128)
    e[0] = 0x02                            # CEA 扩展 tag
    e[1] = 0x03                            # revision 3
    e[2] = 0x0c                            # DTD offset（其后无额外 DTD）
    e[3] = 0x00
    vsdb = bytes.fromhex('67030c001000003c')  # HDMI VSDB, Max_TMDS=60*5=300MHz
    e[4:4 + len(vsdb)] = vsdb
    e[127] = (-sum(e[:127])) & 0xff
    return bytes(e)


def main():
    out_path = sys.argv[1] if len(sys.argv) > 1 else '/tmp/hdmi-virtual.bin'
    edid = make_base() + make_cea()
    assert len(edid) == 256
    assert sum(edid[:128]) % 256 == 0
    assert sum(edid[128:]) % 256 == 0
    open(out_path, 'wb').write(edid)
    print(out_path, len(edid), 'md5', hashlib.md5(edid).hexdigest())


if __name__ == '__main__':
    main()
```

运行、安装并校验：

```bash
python3 /tmp/gen_virtual_edid.py /tmp/hdmi-virtual.bin
# 预期输出：/tmp/hdmi-virtual.bin 256 md5 6eacbcbfebd6c2b9609c624cdaed934a
install -D -m 0644 /tmp/hdmi-virtual.bin /lib/firmware/edid/hdmi-virtual.bin
md5sum /lib/firmware/edid/hdmi-virtual.bin      # 6eacbcbfebd6c2b9609c624cdaed934a
```

### 3.4 运行期注入 EDID 并验证模式表

确认 3.2 通过后再注入 EDID 并验证模式表（`edid_firmware` 是运行期参数，每次启动都需重新注入，除非已完成 3.5 持久化）。

注意：若当前桌面只启用了 HDMI-1（`eDP-1` 处于 disabled），`echo off` 会断开唯一活动输出，画面可能闪烁或短暂黑屏；因此把 `off` 和 `on` 写在同一行连续执行（shell 不依赖画面，会立刻接着写回 `on`），或从 SSH/TTY 执行。`off` 只是运行期状态，即使异常黑屏也可重启恢复（GRUB 的 `video=HDMI-A-1:e` 会重新置 on）：

```bash
echo -n "HDMI-A-1:edid/hdmi-virtual.bin" > /sys/module/drm/parameters/edid_firmware
echo off > /sys/class/drm/card0-HDMI-A-1/status; echo on > /sys/class/drm/card0-HDMI-A-1/status
cat /sys/class/drm/card0-HDMI-A-1/modes
```

预期 `modes` 出现 `2560x1440`、`3072x1920`、`1920x1080`、`1366x768`（另含 Established Timings 带来的 1024x768、800x600、640x480 等模式）。若仍被剪掉，打开 DRM debug 重探后看日志：

```bash
echo 0x1e > /sys/module/drm/parameters/debug
echo off > /sys/class/drm/card0-HDMI-A-1/status; echo on > /sys/class/drm/card0-HDMI-A-1/status
echo 0 > /sys/module/drm/parameters/debug
journalctl -k --since "-2min" | grep -iE "dual mode|CLOCK_HIGH|max TMDS"
```

- 不再出现 `Assuming DP dual mode adaptor presence based on VBT` 且无 `CLOCK_HIGH` → 成功。
- 仍出现 `Assuming ... VBT` → 回查 3.2 各项（`i915_vbt` sha256 是否匹配、`/sys/module/i915/parameters/vbt_firmware` 是否已设）。
- mutter 侧验证：`gdbus call --session --dest org.gnome.Mutter.DisplayConfig /org/gnome/Mutter/DisplayConfig org.gnome.Mutter.DisplayConfig.GetCurrentState` 中 `HDMI-1` 模式表应出现 `2560x1440@~57.95`、`3072x1920@~36.96`、`1920x1080@~99.16`、`1366x768@~209.79`。

### 3.5 验证通过后的持久化

把 EDID 也固化成启动参数（同样因 i915 加载时机在根文件系统挂载后，`/lib/firmware/edid/hdmi-virtual.bin` 可直接访问；如换内核后 i915 进 initramfs，需在 `/etc/initramfs-tools/hooks/` 加脚本拷贝该 bin 并 `update-initramfs -u`）：

```bash
sed -i 's|^GRUB_CMDLINE_LINUX_DEFAULT=.*|GRUB_CMDLINE_LINUX_DEFAULT="quiet splash video=HDMI-A-1:e i915.vbt_firmware=vbt_nodual.bin drm.edid_firmware=HDMI-A-1:edid/hdmi-virtual.bin"|' /etc/default/grub
grep '^GRUB_CMDLINE_LINUX_DEFAULT' /etc/default/grub
update-grub
```

最终目标 `GRUB_CMDLINE_LINUX_DEFAULT` 应类似：
`"quiet splash video=HDMI-A-1:e i915.vbt_firmware=vbt_nodual.bin drm.edid_firmware=HDMI-A-1:edid/hdmi-virtual.bin"`


## 4. 回滚

- 临时回滚 VBT：重启进 GRUB 菜单按 `e`，删掉 `i915.vbt_firmware=vbt_nodual.bin` 后 `Ctrl-X` 启动；或恢复 `/etc/default/grub.bak.vbt` 后 `update-grub`。
- 原始 VBT 备份：`/root/vbt-orig-backup.bin`（同时保留 `/tmp/vbt.bin`）。
- 回滚 EDID 持久化：删掉 GRUB 中 `drm.edid_firmware=...` 并 `update-grub`；运行期清参数：`echo -n "" > /sys/module/drm/parameters/edid_firmware`。

## 5. 关键源码位置（Linux 5.15）

- `drivers/gpu/drm/i915/display/intel_hdmi.c`：`hdmi_port_clock_limit()`、`intel_hdmi_dp_dual_mode_detect()`（`!connector->override_edid && intel_bios_is_port_dp_dual_mode` 分支）、`intel_hdmi_set_edid()`。
- `drivers/gpu/drm/i915/display/intel_bios.c`：`child_dev_is_dp_dual_mode()`（掩码 `DEVICE_TYPE_DP_DUAL_MODE_BITS=0x163F`，目标值 `0x16`）、`intel_bios_is_port_dp_dual_mode()`、`parse_general_definitions()`、`parse_ddi_port()`、`intel_bios_is_valid_vbt()`。
- `drivers/gpu/drm/i915/display/intel_opregion.c`：`intel_load_vbt_firmware()`（`i915.vbt_firmware` 从 `/lib/firmware` 读取，失败/无效回退 OpRegion VBT）。
- `drivers/gpu/drm/drm_edid.c`：`drm_get_override_edid()`（override 优先于 firmware）、`drm_do_get_edid()`、`drm_add_override_edid_modes()`。
- `drivers/gpu/drm/drm_sysfs.c`：`status_store()`（force 变化才重探）。
- `fs/debugfs/file.c`：`debugfs_locked_down()`（lockdown 仅放行 0444 且只读、无 ioctl/mmap 的 debugfs 文件）。
- `drivers/gpu/drm/i915/display/intel_display_debugfs.c`：`i915_vbt` 以 `drm_debugfs_create_files` 导出（0444，lockdown 下可读，用于 dump VBT）。

## 6. 与 X11 方案的关系

X11 会话走 `video=HDMI-A-1:e` + 会话内 `xrandr --newmode/--addmode`（见 `X11_VIRTUAL_DISPLAY.md`），X 驱动提交模式不经过 probe 阶段 `mode_valid` 剪裁，所以不需要 EDID/VBT。Wayland/mutter 的模式表来自内核 connector 模式，必须让内核 probe 接受高分辨率模式，因此走本文的 EDID 固件 + VBT 补丁路线。
