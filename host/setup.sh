#!/usr/bin/env bash
# Base system for the LocalBeat server: the 2012 Mac Mini on Fedora Server.
#
#   sudo ./setup.sh
#
# Safe to run again: every step checks first and only changes what isn't
# right yet. What it does:
#   - disk: system volume to 100 GB, an 800 GB "music" volume at /srv/music
#   - packages the server needs (opus-tools, flac, wireguard-tools, ...)
#   - SSH: keys only, no root login; firewall: SSH and the music port (4533)
#     from the home network only
#   - automatic security updates (dnf5-automatic), reboot when needed
#   - power on again after a power cut (the Mac's chipset setting)
#   - WireGuard (wg0, 10.8.0.1, UDP 51820) and localbeat-people, which adds
#     and removes phones
#   - the admin page (localbeat-admin, https, port 8443, home network only)
#   - localbeat-writers: SSH keys for computers that push rips (LocalBeat
#     Studio), limited to rsync inside /srv/music, home network only
#   - fan control (macfan, next to this script): the fan follows the CPU
#     temperature (the SMC alone keeps it at its minimum under Linux)
#   - switches off what a headless music server doesn't need (Cockpit,
#     Bluetooth, modems, VM guest tools, iSCSI); nothing is uninstalled
set -euo pipefail

VG=fedora
ROOT_SIZE_GB=100
MUSIC_SIZE_GB=800
MUSIC=/srv/music
MUSIC_PORT=4533          # the LocalBeat server (server.toml "listen")
WG_SERVER_IP=10.8.0.1    # the Mac in the tunnel; phones get 10.8.0.2, .3, ...
WG_PORT=51820            # forwarded by the router
ADMIN_PORT=8443          # the admin page, home network only
OWNER=${SUDO_USER:?run with sudo as the user who owns the music}   # owns the music (pushes from the laptop log in as them)
HERE=$(cd "$(dirname "$0")" && pwd)   # macfan, localbeat-people, -admin and -writers come from here

step() { printf '\n==> %s\n' "$*"; }
ok() { printf '    ok: %s\n' "$*"; }
did() { printf '    changed: %s\n' "$*"; }

[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }

step "Disk"
root_gb=$(lvs --noheadings --units g --nosuffix -o lv_size "$VG/root" | awk '{printf "%d", $1}')
if ((root_gb < ROOT_SIZE_GB)); then
    lvextend -r -L "${ROOT_SIZE_GB}G" "$VG/root"
    did "system volume ${root_gb} GB -> ${ROOT_SIZE_GB} GB"
else
    ok "system volume ${root_gb} GB"
fi
if ! lvs "$VG/music" &>/dev/null; then
    lvcreate -y -n music -L "${MUSIC_SIZE_GB}G" "$VG"
    mkfs.xfs -L music "/dev/$VG/music"
    did "music volume ${MUSIC_SIZE_GB} GB created"
else
    ok "music volume exists"
fi
uuid=$(blkid -s UUID -o value "/dev/$VG/music")
if ! grep -q "$uuid" /etc/fstab; then
    # nofail: a broken music volume must not stop the Mac from booting.
    echo "UUID=$uuid $MUSIC xfs defaults,nofail 0 0" >>/etc/fstab
    systemctl daemon-reload
    did "$MUSIC added to /etc/fstab"
fi
mkdir -p "$MUSIC"
if ! mountpoint -q "$MUSIC"; then
    mount "$MUSIC"
    did "$MUSIC mounted"
fi
if [[ $(stat -c %U "$MUSIC") != "$OWNER" ]]; then
    chown "$OWNER:$OWNER" "$MUSIC"
    chmod 755 "$MUSIC"
    did "$MUSIC owned by $OWNER"
fi
ok "$(df -h --output=size,avail "$MUSIC" | tail -1 | awk '{print $1 " music volume, " $2 " free"}')"
vgs --noheadings --units g -o vg_free "$VG" | awk '{print "    unallocated, for growing either volume later: " $1}'

step "Packages"
want=(opus-tools flac wireguard-tools qrencode rsync rsync-rrsync dnf5-plugin-automatic lm_sensors pciutils fastfetch restic rclone)
missing=()
for p in "${want[@]}"; do rpm -q "$p" &>/dev/null || missing+=("$p"); done
if ((${#missing[@]})); then
    dnf -y install "${missing[@]}"
    did "installed ${missing[*]}"
else
    ok "all installed"
fi
# ffmpeg for stream?format=fmp4 (LocalBeat TV; repacks, never re-encodes).
# Fedora's is ffmpeg-free; RPM Fusion's ffmpeg does as well, so keep either.
if command -v ffmpeg &>/dev/null; then
    ok "ffmpeg installed"
else
    dnf -y install ffmpeg-free
    did "installed ffmpeg-free"
fi

step "SSH: keys only"
keys=$(getent passwd "$OWNER" | cut -d: -f6)/.ssh/authorized_keys
[[ -s $keys ]] || { echo "no SSH key in $keys: refusing to turn off passwords" >&2; exit 1; }
conf=/etc/ssh/sshd_config.d/10-localbeat.conf
read -r -d '' want_conf <<'EOF' || true
# LocalBeat server (host/setup.sh): key logins only. Sorted before Fedora's
# own drop-ins, and sshd takes the first value it reads.
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
EOF
if [[ ! -f $conf || $(cat "$conf") != "$want_conf" ]]; then
    printf '%s\n' "$want_conf" >"$conf"
    sshd -t
    systemctl reload sshd
    did "passwords and root login off"
else
    ok "keys only"
fi

step "Firewall: SSH from the home network only"
iface=$(ip route show default | awk '{print $5; exit}')
lan=$(ip -o -4 route show dev "$iface" scope link | awk '{print $1; exit}')
[[ $lan =~ ^(10|172|192\.168)\. ]] || { echo "home network not found (got '$lan')" >&2; exit 1; }
zone=$(firewall-cmd --get-default-zone)
changed=no
for svc in ssh cockpit; do
    if firewall-cmd --permanent --zone="$zone" --query-service="$svc" &>/dev/null; then
        firewall-cmd --permanent --zone="$zone" --remove-service="$svc" >/dev/null
        changed=yes
    fi
done
rule="rule family=\"ipv4\" source address=\"$lan\" service name=\"ssh\" accept"
if ! firewall-cmd --permanent --zone="$zone" --query-rich-rule="$rule" &>/dev/null; then
    firewall-cmd --permanent --zone="$zone" --add-rich-rule="$rule" >/dev/null
    changed=yes
fi
if [[ $changed == yes ]]; then
    firewall-cmd --reload >/dev/null   # established connections (this one) stay up
    did "zone $zone: SSH from $lan only, Cockpit closed"
else
    ok "zone $zone: SSH from $lan only"
fi

step "Firewall: the music port from the home network only"
# Until WireGuard: phones at home reach the server on the LAN. Later the
# tunnel gets it too, and the LAN keeps it for discovery at home.
rule="rule family=\"ipv4\" source address=\"$lan\" port port=\"$MUSIC_PORT\" protocol=\"tcp\" accept"
if ! firewall-cmd --permanent --zone="$zone" --query-rich-rule="$rule" &>/dev/null; then
    firewall-cmd --permanent --zone="$zone" --add-rich-rule="$rule" >/dev/null
    firewall-cmd --reload >/dev/null
    did "TCP $MUSIC_PORT from $lan"
else
    ok "TCP $MUSIC_PORT from $lan"
fi

step "WireGuard: phones reach the server from anywhere"
# The Mac's key is made here and never leaves it. Phones are added with
# localbeat-people (installed next to it). UDP 51820 is open to everyone
# (the router forwards it; WireGuard ignores anything without a key); the
# music port is open to the tunnel's addresses, nothing else is.
conf=/etc/wireguard/wg0.conf
if [[ ! -f $conf ]]; then
    install -d -m700 /etc/wireguard
    (umask 077; printf '[Interface]\nAddress = %s/16\nListenPort = %s\nPrivateKey = %s\n' \
        "$WG_SERVER_IP" "$WG_PORT" "$(wg genkey)" >"$conf")
    did "$conf made (new key for the Mac)"
else
    # Upgrade /24 -> /16 so 10.8.250.0/24 bootstrap invite peers share wg0.
    if grep -qE "^Address *= *${WG_SERVER_IP}/24$" "$conf"; then
        sed -i "s|^Address *= *${WG_SERVER_IP}/24$|Address = ${WG_SERVER_IP}/16|" "$conf"
        systemctl restart wg-quick@wg0 2>/dev/null || true
        did "$conf upgraded to /16 (for bootstrap invite peers)"
    else
        ok "$conf exists"
    fi
fi
if ! systemctl is-enabled --quiet wg-quick@wg0; then
    systemctl enable --now wg-quick@wg0
    did "wg-quick@wg0 on"
elif ! systemctl is-active --quiet wg-quick@wg0; then
    systemctl start wg-quick@wg0
    did "wg-quick@wg0 started"
else
    ok "wg0 up, public key $(wg show wg0 public-key)"
fi
changed=no
if ! firewall-cmd --permanent --zone="$zone" --query-port="$WG_PORT/udp" &>/dev/null; then
    firewall-cmd --permanent --zone="$zone" --add-port="$WG_PORT/udp" >/dev/null
    changed=yes
fi
rule="rule family=\"ipv4\" source address=\"${WG_SERVER_IP%.*}.0/24\" port port=\"$MUSIC_PORT\" protocol=\"tcp\" accept"
if ! firewall-cmd --permanent --zone="$zone" --query-rich-rule="$rule" &>/dev/null; then
    firewall-cmd --permanent --zone="$zone" --add-rich-rule="$rule" >/dev/null
    changed=yes
fi
# Bootstrap invite peers (10.8.250.0/24) may reach ONLY the claim port (8444).
# Permanent admin peers (10.8.0.0/24) may reach the tunnel admin API (8445).
for r in \
    "rule family=\"ipv4\" source address=\"10.8.250.0/24\" port port=\"8444\" protocol=\"tcp\" accept" \
    "rule family=\"ipv4\" source address=\"${WG_SERVER_IP%.*}.0/24\" port port=\"8445\" protocol=\"tcp\" accept"
do
    if ! firewall-cmd --permanent --zone="$zone" --query-rich-rule="$r" &>/dev/null; then
        firewall-cmd --permanent --zone="$zone" --add-rich-rule="$r" >/dev/null
        changed=yes
    fi
done
if [[ $changed == yes ]]; then
    firewall-cmd --reload >/dev/null
    did "UDP $WG_PORT open; TCP $MUSIC_PORT from the tunnel"
else
    ok "UDP $WG_PORT open; TCP $MUSIC_PORT from the tunnel"
fi
[[ -f $HERE/localbeat-people ]] || { echo "localbeat-people not found next to setup.sh" >&2; exit 1; }
if ! cmp -s "$HERE/localbeat-people" /usr/local/sbin/localbeat-people; then
    install -m755 "$HERE/localbeat-people" /usr/local/sbin/localbeat-people
    restorecon /usr/local/sbin/localbeat-people 2>/dev/null || true
    did "localbeat-people installed (sudo localbeat-people add NAME)"
else
    ok "localbeat-people installed"
fi

step "Writers (computers that push rips)"
# The keys themselves are added by the music's owner, without sudo:
#   localbeat-writers add NAME < key.pub
[[ -f $HERE/localbeat-writers ]] || { echo "localbeat-writers not found next to setup.sh" >&2; exit 1; }
if ! cmp -s "$HERE/localbeat-writers" /usr/local/bin/localbeat-writers; then
    install -m755 "$HERE/localbeat-writers" /usr/local/bin/localbeat-writers
    restorecon /usr/local/bin/localbeat-writers 2>/dev/null || true
    did "localbeat-writers installed (localbeat-writers add NAME < key.pub, as $OWNER)"
else
    ok "localbeat-writers installed"
fi
# The writers' keys run this: rsync (through rrsync) or moving songs out of
# the library into $LIBRARY/Removed (LocalBeat Studio's "Remove from library").
[[ -f $HERE/localbeat-writer-session ]] || { echo "localbeat-writer-session not found next to setup.sh" >&2; exit 1; }
if ! cmp -s "$HERE/localbeat-writer-session" /usr/local/bin/localbeat-writer-session; then
    install -m755 "$HERE/localbeat-writer-session" /usr/local/bin/localbeat-writer-session
    restorecon /usr/local/bin/localbeat-writer-session 2>/dev/null || true
    did "localbeat-writer-session installed"
else
    ok "localbeat-writer-session installed"
fi
keys_file="$(getent passwd "$OWNER" | cut -d: -f6)/.ssh/authorized_keys"
# Keys added before it ran rrsync directly: they get the session script.
ok "$(sudo -u "$OWNER" env KEYS_FILE="$keys_file" /usr/local/bin/localbeat-writers upgrade 2>&1 || true)"
writers=$(sudo -u "$OWNER" env KEYS_FILE="$keys_file" \
    /usr/local/bin/localbeat-writers list 2>/dev/null | cut -f1 | paste -sd, - || true)
ok "writers: ${writers:-none yet}"

step "Admin page (add and remove people from a browser)"
# https://<the Mac's home address>:8443, home network only, a self-made
# certificate (the browser warns once), an admin password.
[[ -f $HERE/localbeat-admin ]] || { echo "localbeat-admin not found next to setup.sh" >&2; exit 1; }
lan_ip=$(ip -o -4 addr show dev "$iface" | awk '{print $4; exit}' | cut -d/ -f1)
# Approving an admin computer adds its key with localbeat-writers, as the
# music's owner, in their ~/.ssh: the only part of /home the page can see.
music_owner=$(stat -c %U /srv/music)
owner_ssh=$(getent passwd "$music_owner" | cut -d: -f6)/.ssh
install -d -m700 -o "$music_owner" -g "$(id -gn "$music_owner")" "$owner_ssh"
restart=no
if ! cmp -s "$HERE/localbeat-admin" /usr/local/sbin/localbeat-admin; then
    install -m755 "$HERE/localbeat-admin" /usr/local/sbin/localbeat-admin
    restorecon /usr/local/sbin/localbeat-admin 2>/dev/null || true
    restart=yes
    did "localbeat-admin installed"
fi
if [[ ! -f /etc/localbeat/admin.crt ]]; then
    install -d -m750 -o root -g root /etc/localbeat 2>/dev/null || true
    (umask 077; openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 \
        -subj "/CN=LocalBeat server" \
        -addext "subjectAltName=DNS:$(hostname),DNS:$(hostname).local,IP:$lan_ip" \
        -keyout /etc/localbeat/admin.key -out /etc/localbeat/admin.crt 2>/dev/null)
    chmod 644 /etc/localbeat/admin.crt
    restart=yes
    did "certificate made (10 years, for $lan_ip)"
fi
unit=/etc/systemd/system/localbeat-admin.service
read -r -d '' want_unit <<EOF || true
[Unit]
Description=LocalBeat admin page (add and remove people)
After=network-online.target wg-quick@wg0.service
Wants=network-online.target wg-quick@wg0.service
# Starts once there is an admin password: sudo localbeat-admin set-password
ConditionPathExists=/etc/localbeat/admin-password

[Service]
ExecStart=/usr/local/sbin/localbeat-admin serve --listen $lan_ip:$ADMIN_PORT --claim-listen $WG_SERVER_IP:8444 --tunnel-admin-listen $WG_SERVER_IP:8445
Restart=on-failure
RestartSec=5
# Root, because adding a person changes WireGuard (via localbeat-people);
# writable: WireGuard's and LocalBeat's settings (join requests in
# /etc/localbeat/requests), and the music owner's ~/.ssh, where approving an
# admin computer adds its key (localbeat-writers, run as that owner).
ProtectSystem=strict
ReadWritePaths=/etc/wireguard /etc/localbeat /var/lib/localbeat
ProtectHome=tmpfs
BindPaths=$owner_ssh
PrivateTmp=yes
NoNewPrivileges=yes
CapabilityBoundingSet=CAP_NET_ADMIN CAP_CHOWN CAP_DAC_OVERRIDE CAP_FOWNER CAP_SETUID CAP_SETGID
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK
ProtectKernelModules=yes
ProtectControlGroups=yes
LockPersonality=yes

[Install]
WantedBy=multi-user.target
EOF
if [[ ! -f $unit || $(cat "$unit") != "$want_unit" ]]; then
    printf '%s\n' "$want_unit" >"$unit"
    systemctl daemon-reload
    restart=yes
    did "localbeat-admin.service written"
fi
systemctl enable --quiet localbeat-admin.service
rule="rule family=\"ipv4\" source address=\"$lan\" port port=\"$ADMIN_PORT\" protocol=\"tcp\" accept"
if ! firewall-cmd --permanent --zone="$zone" --query-rich-rule="$rule" &>/dev/null; then
    firewall-cmd --permanent --zone="$zone" --add-rich-rule="$rule" >/dev/null
    firewall-cmd --reload >/dev/null
    did "TCP $ADMIN_PORT from $lan"
fi
if [[ ! -f /etc/localbeat/admin-password ]]; then
    echo "    to do: sudo localbeat-admin set-password && sudo systemctl start localbeat-admin"
else
    if [[ $restart == yes ]] || ! systemctl is-active --quiet localbeat-admin; then
        systemctl restart localbeat-admin
    fi
    sleep 1
    if systemctl is-active --quiet localbeat-admin; then
        ok "https://$lan_ip:$ADMIN_PORT"
    else
        echo "    FAILED: localbeat-admin isn't running: journalctl -u localbeat-admin" >&2
    fi
fi

step "Encrypted backup (Restic + optional Rclone)"
[[ -f $HERE/localbeat-backup ]] || { echo "localbeat-backup not found next to setup.sh" >&2; exit 1; }
if ! cmp -s "$HERE/localbeat-backup" /usr/local/sbin/localbeat-backup; then
    install -m755 "$HERE/localbeat-backup" /usr/local/sbin/localbeat-backup
    restorecon /usr/local/sbin/localbeat-backup 2>/dev/null || true
    did "localbeat-backup installed"
else
    ok "localbeat-backup installed"
fi
install -d -m755 /var/lib/localbeat
install -d -m700 /var/cache/localbeat-restic

reload_backup_units=no
write_unit() {
    local path=$1 content=$2
    if [[ ! -f $path || $(cat "$path") != "$content" ]]; then
        printf '%s\n' "$content" >"$path"
        reload_backup_units=yes
        did "$(basename "$path") written"
    fi
}

read -r -d '' want_backup_svc <<EOF || true
[Unit]
Description=LocalBeat encrypted incremental backup
After=network-online.target
Wants=network-online.target
RequiresMountsFor=$MUSIC
ConditionPathExists=/etc/localbeat/backup.conf

[Service]
Type=oneshot
Environment=RESTIC_CACHE_DIR=/var/cache/localbeat-restic
ExecStart=/usr/local/sbin/localbeat-backup run
Nice=10
IOSchedulingClass=idle
ProtectHome=yes
PrivateTmp=yes
NoNewPrivileges=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
LockPersonality=yes
EOF
write_unit /etc/systemd/system/localbeat-backup.service "$want_backup_svc"

read -r -d '' want_backup_timer <<'EOF' || true
[Unit]
Description=LocalBeat nightly encrypted backup (2:00 AM)

[Timer]
OnCalendar=*-*-* 02:00:00
RandomizedDelaySec=15m
Persistent=true

[Install]
WantedBy=timers.target
EOF
write_unit /etc/systemd/system/localbeat-backup.timer "$want_backup_timer"

read -r -d '' want_check_svc <<'EOF' || true
[Unit]
Description=LocalBeat weekly backup integrity check (1% data subset)
After=network-online.target
Wants=network-online.target
ConditionPathExists=/etc/localbeat/backup.conf

[Service]
Type=oneshot
Environment=RESTIC_CACHE_DIR=/var/cache/localbeat-restic
ExecStart=/usr/local/sbin/localbeat-backup check --read-data-subset 1%
Nice=10
IOSchedulingClass=idle
ProtectHome=yes
PrivateTmp=yes
NoNewPrivileges=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
LockPersonality=yes
EOF
write_unit /etc/systemd/system/localbeat-backup-check.service "$want_check_svc"

read -r -d '' want_check_timer <<'EOF' || true
[Unit]
Description=LocalBeat weekly backup integrity check (Sunday 3:30 AM)

[Timer]
OnCalendar=Sun *-*-* 03:30:00
RandomizedDelaySec=15m
Persistent=true

[Install]
WantedBy=timers.target
EOF
write_unit /etc/systemd/system/localbeat-backup-check.timer "$want_check_timer"

read -r -d '' want_debounce_svc <<'EOF' || true
[Unit]
Description=Schedule debounced LocalBeat backup after new music is pushed
ConditionPathExists=/etc/localbeat/backup.conf

[Service]
Type=oneshot
ExecStart=/usr/local/sbin/localbeat-backup schedule-soon --delay 900
EOF
write_unit /etc/systemd/system/localbeat-backup-debounce.service "$want_debounce_svc"

read -r -d '' want_watch_path <<EOF || true
[Unit]
Description=Watch LocalBeat music library for new albums to back up
ConditionPathExists=/etc/localbeat/backup.conf

[Path]
PathChanged=$MUSIC/FLAC
PathChanged=$MUSIC/Miscellaneous
Unit=localbeat-backup-debounce.service

[Install]
WantedBy=multi-user.target
EOF
write_unit /etc/systemd/system/localbeat-backup-watch.path "$want_watch_path"

if [[ $reload_backup_units == yes ]]; then
    systemctl daemon-reload
fi
if [[ -f /etc/localbeat/backup.conf ]]; then
    for u in localbeat-backup.timer localbeat-backup-check.timer localbeat-backup-watch.path; do
        if ! systemctl is-enabled --quiet "$u"; then
            systemctl enable --now "$u"
            did "$u on"
        else
            ok "$u on"
        fi
    done
else
    echo "    to do: sudo localbeat-backup init --repo rclone:gdrive:LocalBeatBackup"
fi

step "Automatic security updates"
read -r -d '' want_auto <<'EOF' || true
# LocalBeat server (host/setup.sh): apply security updates daily, and reboot
# (5 minutes' warning) when one needs it, e.g. a new kernel.
[commands]
upgrade_type = security
apply_updates = yes
reboot = when-needed
reboot_command = "shutdown -r +5 'Rebooting after security updates'"

[emitters]
emit_via = stdio
EOF
if [[ ! -f /etc/dnf/automatic.conf || $(cat /etc/dnf/automatic.conf) != "$want_auto" ]]; then
    printf '%s\n' "$want_auto" >/etc/dnf/automatic.conf
    did "/etc/dnf/automatic.conf written"
fi
if ! systemctl is-enabled --quiet dnf5-automatic.timer; then
    systemctl enable --now dnf5-automatic.timer
    did "dnf5-automatic.timer on"
else
    ok "dnf5-automatic.timer on"
fi

step "Power on after a power cut"
# Intel 7-series chipset (HM77 here): register 0xa4 bit 0 (AFTERG3_EN) set
# means "stay off after power loss"; 0 means power on. macOS's setting is lost
# on Linux, so write it at every boot.
if [[ $(lspci -n -s 00:1f.0 | awk '{print $3}') == 8086:1e57 ]]; then
    unit=/etc/systemd/system/power-on-after-power-cut.service
    if [[ ! -f $unit ]]; then
        cat >"$unit" <<'EOF'
[Unit]
Description=Power on again after a power cut (Mac Mini, Intel HM77 chipset)

[Service]
Type=oneshot
ExecStart=/usr/bin/setpci -s 00:1f.0 0xa4.b=0

[Install]
WantedBy=multi-user.target
EOF
        systemctl daemon-reload
        did "unit written"
    fi
    systemctl enable --now power-on-after-power-cut.service &>/dev/null
    # Only bit 0 matters; other bits (e.g. 0x08) are unrelated chipset settings.
    if (( (0x$(setpci -s 00:1f.0 0xa4.b) & 1) == 0 )); then
        ok "powers on after a power cut (register 0xa4 bit 0 clear)"
    else
        echo "    FAILED: register 0xa4 bit 0 still set: the Mac will stay off after a power cut" >&2
    fi
else
    echo "    skipped: not the Mac Mini's HM77 chipset ($(lspci -n -s 00:1f.0))"
fi

step "Fan control"
if [[ -d /sys/devices/platform/applesmc.768 ]]; then
    [[ -f $HERE/macfan ]] || { echo "macfan not found next to setup.sh" >&2; exit 1; }
    restart=no
    if ! cmp -s "$HERE/macfan" /usr/local/sbin/macfan; then
        install -m755 "$HERE/macfan" /usr/local/sbin/macfan
        restorecon /usr/local/sbin/macfan 2>/dev/null || true
        restart=yes
        did "/usr/local/sbin/macfan installed"
    fi
    unit=/etc/systemd/system/macfan.service
    read -r -d '' want_unit <<'EOF' || true
[Unit]
Description=Mac Mini fan control (the fan follows the CPU temperature)
ConditionPathExists=/sys/devices/platform/applesmc.768

[Service]
ExecStart=/usr/local/sbin/macfan
Restart=always
RestartSec=5
# Writes only the SMC's fan settings in /sys; nothing else.
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateNetwork=yes
NoNewPrivileges=yes

[Install]
WantedBy=multi-user.target
EOF
    if [[ ! -f $unit || $(cat "$unit") != "$want_unit" ]]; then
        printf '%s\n' "$want_unit" >"$unit"
        systemctl daemon-reload
        restart=yes
        did "macfan.service written"
    fi
    systemctl enable --quiet macfan.service
    if [[ $restart == yes ]] || ! systemctl is-active --quiet macfan.service; then
        systemctl restart macfan.service
    fi
    sleep 3
    if systemctl is-active --quiet macfan.service; then
        ok "macfan running: fan at $(cat /sys/devices/platform/applesmc.768/hwmon/hwmon*/fan1_input) RPM (journalctl -u macfan)"
    else
        echo "    FAILED: macfan.service isn't running: journalctl -u macfan" >&2
    fi
else
    echo "    skipped: no Apple SMC (not a Mac)"
fi

step "The music service waits for the music volume"
dropin=/etc/systemd/system/localbeat-server.service.d/music-volume.conf
if [[ ! -f $dropin ]]; then
    mkdir -p "$(dirname "$dropin")"
    printf '[Unit]\nRequiresMountsFor=%s\n' "$MUSIC" >"$dropin"
    systemctl daemon-reload
    did "drop-in written (for when the server is installed)"
else
    ok "drop-in present"
fi

step "Switch off what a headless music server doesn't need"
off=(cockpit.socket bluetooth.service ModemManager.service qemu-guest-agent.service
     vmtoolsd.service vgauthd.service iscsi-onboot.service iscsi-starter.service
     iscsid.socket iscsiuio.socket multipathd.service)
for u in "${off[@]}"; do
    if systemctl is-enabled --quiet "$u" 2>/dev/null; then
        systemctl disable --now "$u" &>/dev/null
        did "$u off"
    fi
done
ok "done"

printf '\nAll set. Running it again changes nothing.\n'
