#!/bin/bash
# 在假车机里放一些样例文件。全部现场生成，没有真实的录像、照片或地址。
set -euo pipefail
export LANG=C.UTF-8 TZ=CST-8
# 和真车一样：能放东西的是 /opt/games/usr，它外面那层和系统在一起，只能读。
usb=/mnt/usb games=/opt/games/usr
# 同时来了两个就排队，后来的看到已经好了。
exec 9> "$games/.filling" && flock 9
[ -e "$games/.filled-7" ] && exit 0
find "$usb" "$games" /var/log /home -mindepth 1 -maxdepth 1 ! -name evuios -exec rm -rf {} + 2>/dev/null || true
mkdir -p "$usb" "$games" && cd /tmp

# 一张画出来的街景，四个方向颜色不同。
scene() { # 名字 天空 地面 说明
  convert -size 1280x960 gradient:"$2" \
    -fill "$3" -draw 'rectangle 0,560 1280,960' \
    -fill '#3a3f47' -draw 'polygon 520,560 760,560 1180,960 100,960' \
    -fill '#e9e4d4' -draw 'polygon 634,600 646,600 652,680 628,680' -draw 'polygon 624,730 656,730 670,850 610,850' \
    -fill '#8b97a6' -draw 'rectangle 60,330 230,560' -draw 'rectangle 250,400 380,560' -fill '#a3aebb' -draw 'rectangle 900,290 1040,560' -draw 'rectangle 1070,380 1240,560' \
    -fill '#d8dee6' -draw 'rectangle 90,360 120,390' -draw 'rectangle 150,360 180,390' -draw 'rectangle 90,430 120,460' -draw 'rectangle 930,330 960,360' -draw 'rectangle 980,330 1010,360' -draw 'rectangle 930,400 960,430' \
    "$1.png"
}
scene front '#5b9bd5-#dcebf7' '#7c9b6b'; scene back '#e8a86b-#f7e3cf' '#8a8f6d'; scene left_repeater '#6fa8c9-#e6eef2' '#86a07a'; scene right_repeater '#7f8fc4-#e4e6f4' '#7a9380'
# 一辆开过去的车，左上角有时间，看得出在播放。
clip() { # 方向 秒数 输出
  ffmpeg -v error -y -loop 1 -i "$1.png" -f lavfi -i "color=0xc0392b:s=130x60:r=24" -filter_complex \
    "[0][1]overlay=x='mod(t*170\,1410)-130':y=640:shortest=0,drawtext=fontfile=/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf:text='$1  %{pts\:hms}':x=30:y=30:fontsize=34:fontcolor=white:box=1:boxcolor=black@0.45:boxborderw=12" \
    -t "$2" -r 24 -c:v libx264 -preset ultrafast -crf 30 -pix_fmt yuv420p -movflags +faststart "$3"
}
for c in front back left_repeater right_repeater; do clip $c 12 "clip-$c.mp4" & done; wait

event() { # 文件夹 起始时刻 原因
  local d="$usb/TeslaCam/$1" t
  mkdir -p "$d"
  for m in $4; do for c in front back left_repeater right_repeater; do
    t="$2-$m-07-$c.mp4"; cp "clip-$c.mp4" "$d/$t"; touch -d "${2%_*} ${2#*_}:$m" "$d/$t" 2>/dev/null || true
  done; done
  printf '{"timestamp":"%s","city":"","est_lat":"0","est_lon":"0","reason":"%s","camera":"0"}\n' "${2%_*}T${2#*_}:32:07" "$3" > "$d/event.json"
  convert front.png -resize 640x480 "$d/thumb.png"
}
event SavedClips/2026-12-20_18-32-07 2026-12-20_18 user_interaction_dashcam_icon_tapped "31 32"
event SavedClips/2026-12-24_08-05-40 2026-12-24_08 user_interaction_honk "04 05"
event SentryClips/2026-12-25_09-14-55 2026-12-25_09 sentry_aware_object_detection "13 14"
event RecentClips/2026-12-27 2026-12-27_15 "" "10 11 12 13 14 15 16 17 18 19 20 21"
rm "$usb"/TeslaCam/RecentClips/2026-12-27/{event.json,thumb.png}

mkdir -p "$usb/照片/2026 国庆" "$usb/音乐/周杰伦" "$usb/音乐/路上听" "$usb/Boombox" "$usb/文档"
# 画出来的风景：天空、太阳和一层层的山。
hills() { # 天空上 天空下 山的颜色 起伏 输出 宽 高
  local w=$6 h=$7 args=() layer x y points shade
  for layer in 0 1 2 3; do
    points="0,$h"
    for x in $(seq 0 40 "$w"); do
      y=$(awk -v x="$x" -v l="$layer" -v s="$4" -v h="$h" 'BEGIN { printf "%d", h * (0.46 + l * 0.13) + sin(x / (210 - l * 30) + s + l * 2.1) * h * 0.055 + sin(x / (83 - l * 9) + s * 3 + l) * h * 0.022 }')
      points="$points $x,$y"
    done
    # 越远越淡。
    shade=$(awk -v c="${3#\#}" -v k=$((62 - layer * 18)) 'function n(s) { return (index(d, substr(s, 1, 1)) - 1) * 16 + index(d, substr(s, 2, 1)) - 1 } BEGIN { d = "0123456789abcdef"; for (i = 1; i < 6; i += 2) { v = n(substr(c, i, 2)); r = r sprintf("%02x", v + (235 - v) * k / 100) } print r }')
    args+=(-fill "#$shade" -draw "polygon $points $w,$h")
  done
  convert -size "${w}x$h" gradient:"$1-$2" -fill '#fff6dc' -draw "circle $((w * 7 / 10)),$((h * 3 / 10)) $((w * 7 / 10)),$((h * 3 / 10 + h / 16))" -blur 0x1 "${args[@]}" -quality 88 "$5"
}
hills '#f08a5d' '#ffe2b8' '#5b2a4e' 1 "$usb/照片/2026 国庆/海边日落.jpg" 1600 1200 &
hills '#6bb3e8' '#e4f3fb' '#1f5a3d' 2 "$usb/照片/2026 国庆/山间公路.jpg" 1600 1200 &
hills '#9fc7d8' '#f6eee0' '#2c5d73' 3 "$usb/照片/2026 国庆/湖面清晨.jpg" 1600 1200 &
hills '#3a3f78' '#f0b98a' '#8a4b1f' 4 "$usb/照片/2026 国庆/沙漠露营.jpg" 1600 1200 &
hills '#5c8fd6' '#f3f8ff' '#44608c' 5 "$usb/照片/2026 国庆/雪山.jpg" 1600 1200 &
hills '#8ecae6' '#fefae0' '#4f7a28' 6 "$usb/照片/2026 国庆/梯田.jpg" 1200 1600 &
hills '#264653' '#e9c46a' '#1d3340' 7 "$usb/照片/车库门口.jpg" 2400 1350 &
wait
printf '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 400 240"><rect width="400" height="240" fill="#fdf6e3"/><path d="M40 170h320l-30-60-70-40H150l-60 40z" fill="#c0392b"/><circle cx="110" cy="172" r="30" fill="#333"/><circle cx="290" cy="172" r="30" fill="#333"/></svg>' > "$usb/照片/小车图标.svg"
tone() { ffmpeg -v error -y -f lavfi -i "sine=f=$1:d=$2" -f lavfi -i "sine=f=$(( $1 * 3 / 2 )):d=$2" -filter_complex "amix=2,afade=in:d=1,afade=out:st=$(( $2 - 2 )):d=2,volume=0.5" -b:a 128k -metadata title="$4" "$3"; }
tone 262 24 "$usb/音乐/路上听/示例曲子 1.mp3" "示例曲子 1"; tone 330 18 "$usb/音乐/路上听/示例曲子 2.mp3" "示例曲子 2"; tone 392 20 "$usb/音乐/路上听/示例曲子 3.m4a" "示例曲子 3"
rmdir "$usb/音乐/周杰伦"
ffmpeg -v error -y -f lavfi -i "sine=f=880:d=0.4" -f lavfi -i "sine=f=1175:d=0.5" -filter_complex "concat=n=2:v=0:a=1" "$usb/LockChime.wav"
cp "$usb/LockChime.wav" "$usb/Boombox/叮咚.wav"
{ echo '日期,出发,到达,里程(km),耗电(kWh)'; for d in $(seq 1 26); do printf '2026-12-%02d,家,公司,%d.%d,%d.%d\n' "$d" $((18 + d % 5)) $((d % 10)) $((2 + d % 3)) $((d * 7 % 10)); done; } > "$usb/文档/12 月行程.csv"
printf '停车场在负二层 B 区 217。\r\n充电卡放在手套箱。\r\n年检到 2027 年 6 月。\r\n' | iconv -t GB18030 > "$usb/文档/老电脑写的备忘.txt"
printf '# 出门前检查\n\n- 胎压：前后都是 2.9\n- 玻璃水\n- 充到 90%%\n\n## 要带的东西\n\n1. 充电线\n2. 折叠椅\n3. 相机和三脚架\n' > "$usb/文档/自驾清单.md"
( cd "$usb/照片" && tar -czf "$usb/文档/照片备份.tar.gz" "2026 国庆" )

d=$games/evuios/data
for a in evui.connect evui.trips evui.automation evui.sentry-viewer community.music; do
  mkdir -p "$d/$a@$(printf %s $a | sha1sum | cut -c1-16)/files"; printf '{"theme":"auto","version":3}\n' > "$d/$a@$(printf %s $a | sha1sum | cut -c1-16)/kv.json"
done
mkdir -p $games/{下载,安装包} /home/tesla/.config
head -c 30000000 /dev/urandom > $games/安装包/示例应用-1.2.0.evpkg
printf '{\n  "volume": 30,\n  "brightness": 0.65,\n  "wifi": {\n    "auto_join": true,\n    "known": ["家", "公司"]\n  },\n  "night_mode": "auto"\n}\n' > $games/下载/settings.json
cat > $games/下载/check.sh <<'S'
#!/bin/bash
# 看看车机现在忙不忙。
set -eu
echo "内存："; free -h
echo; echo "占用最多的五个程序："
ps -eo pid,pcpu,pmem,comm --sort=-pcpu | head -6
for i in 3 2 1; do echo "还有 $i 秒"; sleep 1; done
echo "好了"
S
chmod 755 $games/下载/check.sh
head -c 700000 /dev/zero | gzip > $games/下载/日志备份.gz
ln -s /mnt/usb/TeslaCam $games/记录仪
ln -s /mnt/usb/已经不在了 $games/坏掉的链接
{ for h in $(seq 0 15); do for m in $(seq 0 59); do printf '2026-12-27 %02d:%02d:%02d carserver[812]: 状态正常，温度 %d，电压 %d.%d\n' $h $m $((m*7%60)) $((30+m%9)) $((12+m%2)) $((m%10)); [ $((m % 17)) = 0 ] && printf '2026-12-27 %02d:%02d:%02d connmand[640]: wlan0 信号 -%d dBm，重新扫描\n' $h $m $((m*7%60)) $((40+m)); done; done; echo '2026-12-27 16:00:01 kernel: usb 1-2: new high-speed USB device number 5 using xhci_hcd'; } > /var/log/syslog
for i in 1 2 3; do head -c $((i*220000)) /var/log/syslog | tail -c 90000 > /var/log/syslog.$i; done
cp /var/log/syslog.1 /var/log/connman.log
printf 'export EDITOR=vi\nalias ll="ls -alh"\n' > /home/tesla/.bashrc; printf '{"wake":"ble"}\n' > /home/tesla/.config/car.json
chown -R 1000:1000 /home/tesla
touch -d '2026-12-24 21:40' "$usb/文档/自驾清单.md" "$games/下载/settings.json"; touch -d '2026-12-10 08:12' "$usb/LockChime.wav" $games/安装包/*
touch "$games/.filled-7"
