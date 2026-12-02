#!/bin/bash
set -euo pipefail

# Replace the whole GRUB_CMDLINE_LINUX_DEFAULT line: force the connector on so a
# virtual screen exists without a real monitor.
kernel_name=HDMI-A-1
xrandr_name=HDMI-1-1
grub_file=/etc/default/grub

# if kernel_name not in /sys/class/drm/card[0-9]*- then print all kernel_name and exit
if ! ls -d /sys/class/drm/card*-"$kernel_name" >/dev/null 2>&1; then
    echo "Kernel name $kernel_name not found"
    echo "Available kernel names:"
    for d in /sys/class/drm/card[0-9]*-*; do
        printf '%-12s %s\n' "${d#/sys/class/drm/card[0-9]-}" "$(cat "$d/status")"
    done
    exit 1
fi

# if xrandr_name not in xrandr then print all xrandr_name and exit
if ! xrandr | grep -q "$xrandr_name"; then
    echo "Xrandr name $xrandr_name not found"
    echo "Available xrandr names:"
    xrandr
    exit 1
fi

# Keyed on the parameter itself, not on the backup file: a reverted or
# package-updated /etc/default/grub has to be repaired on the next run too.
if ! grep -qF "video=${kernel_name}:e" "$grub_file"; then
    sudo cp "$grub_file" "$grub_file.bak.$(date +%Y%m%d%H%M%S)"
    sudo sed -i -E "s|^GRUB_CMDLINE_LINUX_DEFAULT=.*|GRUB_CMDLINE_LINUX_DEFAULT=\"quiet splash video=${kernel_name}:e\"|" "$grub_file"
    grep -qF "video=${kernel_name}:e" "$grub_file" || { echo "error: failed to update $grub_file" >&2; exit 1; }
    sudo update-grub
fi

# if xrandr_name is not connected then print reboot info and exit
if ! xrandr | grep -q "$xrandr_name connected"; then
    echo "Xrandr name $xrandr_name is not connected"
    echo "Please connect $xrandr_name and reboot"
    exit 1
fi

# Add custom resolutions
# 3072x1920@30Hz
if ! xrandr --newmode "3072x1920"  272.00  3072 3288 3744 4256  1920 1923 1928 1968 -hsync +vsync; then
    echo "Mode 3072x1920 already exists"
fi
if ! xrandr --addmode $xrandr_name 3072x1920; then
    echo "Mode 3072x1920 already added"
fi
# 2560x1440@60Hz
if ! xrandr --newmode "2560x1440"  297.00  2560 2752 3024 3488  1440 1443 1448 1481 -hsync +vsync; then
    echo "Mode 2560x1440 already exists"
fi
if ! xrandr --addmode $xrandr_name 2560x1440; then
    echo "Mode 2560x1440 already added"
fi
