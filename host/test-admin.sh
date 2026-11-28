#!/usr/bin/env bash
# Tests localbeat-admin against a scratch localbeat-people setup, as a normal
# user (no root, nothing real touched). Run on the Mac from ~/localbeat after
# copying localbeat-admin, localbeat-people and localbeat-writers there:
# bash test-admin.sh. Elsewhere: D=path/to/host bash host/test-admin.sh
# (needs wg, openssl, qrencode, curl, ssh-keygen, python3). localbeat-people
# runs the music server's binary: SERVER_BIN (default
# /usr/local/bin/localbeat-server).
set -u
D=${D:-$HOME/localbeat}
T=$(mktemp -d); cd "$T"; umask 077
printf "[Interface]\nAddress = 10.8.0.1/24\nListenPort = 51820\nPrivateKey = %s\n" "$(wg genkey)" > wg0.conf
echo vpn.example.com > endpoint
mkdir music
ssh-keygen -q -t ed25519 -N '' -f hostkey
export WG_CONF=$T/wg0.conf ENDPOINT_FILE=$T/endpoint PEOPLE_DIR=$T/people USERS_FILE=$T/users NO_SYNC=1
export SERVER_BIN=${SERVER_BIN:-/usr/local/bin/localbeat-server}
export PEOPLE_CMD=$D/localbeat-people PASSWORD_FILE=$T/pw CERT=$T/c.crt KEY=$T/c.key
export WRITERS_CMD=$D/localbeat-writers KEYS_FILE=$T/authorized_keys LAN=192.168.1.0/24 LIBRARY=$T/music \
    RRSYNC=/bin/true SESSION=/bin/true MUSIC_DIR=$T/music HOST_KEY_FILE=$T/hostkey.pub REQUESTS_DIR=$T/requests INVITES_DIR=$T/invites APK_FILE=$T/test.apk \
    BACKUP_CMD=$T/fake-backup BACKUP_STATUS_FILE=$T/backup-status.json
printf 'PK-fake-apk' > "$APK_FILE"
cat > "$BACKUP_CMD" <<'BEOF'
#!/usr/bin/env bash
st="$BACKUP_STATUS_FILE"
case "$1" in
  status)
    if [ -f "$st" ]; then cat "$st"; else
      echo '{"configured":true,"repo":"rclone:gdrive:LocalBeatBackup","state":"ok","paused":false,"running":false,"seeded":true,"seed_percent":100.0,"snapshot_count":4,"last_run_at":"2026-11-25T07:00:00Z","last_run_ok":true,"last_check_at":"2026-11-24T08:00:00Z","last_check_ok":true}'
    fi ;;
  pause)
    echo '{"configured":true,"repo":"rclone:gdrive:LocalBeatBackup","state":"paused","paused":true,"running":false,"seeded":true,"seed_percent":100.0,"snapshot_count":4,"last_run_at":"2026-11-25T07:00:00Z","last_run_ok":true}' > "$st" ;;
  resume)
    echo '{"configured":true,"repo":"rclone:gdrive:LocalBeatBackup","state":"ok","paused":false,"running":false,"seeded":true,"seed_percent":100.0,"snapshot_count":4,"last_run_at":"2026-11-25T07:00:00Z","last_run_ok":true}' > "$st" ;;
  run) exit 0 ;;
esac
BEOF
chmod +x "$BACKUP_CMD"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj /CN=test \
    -keyout c.key -out c.crt 2>/dev/null
python3 -I -c "import importlib.util as u, importlib.machinery as m; l=m.SourceFileLoader('a','$D/localbeat-admin'); mod=u.module_from_spec(u.spec_from_loader('a',l)); l.exec_module(mod); open('$T/pw','w').write(mod.hash_password('correct horse')+chr(10))"
python3 -I "$D/localbeat-admin" serve --listen 127.0.0.1:18443 --claim-listen 127.0.0.1:18444 --tunnel-admin-listen 127.0.0.1:18445 2>admin.log &
PID=$!; sleep 1
U=https://127.0.0.1:18443
UC=http://127.0.0.1:18444
UA=http://127.0.0.1:18445
c() { curl -sk -o body -w "%{http_code}" "$@"; }
pass=0; fail=0
check() { if [ "$2" = "$3" ]; then pass=$((pass+1)); echo "ok   $1"; else fail=$((fail+1)); echo "FAIL $1: got $2, want $3"; fi; }

check "no password -> 401" "$(c $U/)" 401
s=$(date +%s); check "wrong password -> 401" "$(c -u admin:nope $U/)" 401
check "wrong password is slowed" "$(( $(date +%s) - s >= 2 ))" 1
A=(-u admin:'correct horse')
check "home page" "$(c "${A[@]}" $U/)" 200
check "empty list" "$(grep -c 'No one yet' body)" 1
tok=$(grep -o 'name="csrf" value="[^"]*"' body | head -1 | sed 's/.*value="//; s/"$//')
check "no token -> 403" "$(c "${A[@]}" -d name=alice $U/add)" 403
check "other site's Origin -> 403" "$(c "${A[@]}" -H 'Origin: https://evil.example' -d "csrf=$tok&name=alice" $U/add)" 403
check "bad name -> 400" "$(c "${A[@]}" -d "csrf=$tok&name=Bad%20Name" $U/add)" 400
check "add alice" "$(c "${A[@]}" -H "Origin: $U" -d "csrf=$tok&name=alice" $U/add)" 200
check "two QR codes" "$(grep -o '<svg' body | wc -l)" 2
check "secret shown = secret saved" "$(grep -c "$(cat people/alice)" body)" 1
check "no-store" "$(curl -sk -D - -o /dev/null "${A[@]}" $U/ | grep -ci 'cache-control: no-store')" 1
check "referrer policy keeps the Origin" "$(curl -sk -D - -o /dev/null "${A[@]}" $U/ | grep -ci 'referrer-policy: same-origin')" 1
check "Origin: null -> 403" "$(c "${A[@]}" -H 'Origin: null' -d "csrf=$tok&name=zed" $U/add)" 403
check "add alice again -> error" "$(c "${A[@]}" -d "csrf=$tok&name=alice" $U/add)" 400
check "  says already there" "$(grep -c 'already there' body)" 1
c "${A[@]}" $U/ >/dev/null
check "list shows alice" "$(grep -c '<b>alice</b>' body)" 1
old=$(cat people/alice)
check "new login" "$(c "${A[@]}" -d "csrf=$tok&name=alice" $U/login)" 200
check "  one QR code" "$(grep -o '<svg' body | wc -l)" 1
check "  secret changed" "$([ "$old" != "$(cat people/alice)" ] && echo yes)" yes
check "remove confirm page" "$(c "${A[@]}" "$U/remove?name=alice")" 200
check "remove" "$(c "${A[@]}" -d "csrf=$tok&name=alice" $U/remove)" 303
check "  peer gone" "$(grep -c 'person: alice' wg0.conf)" 0
check "  login gone" "$([ -e people/alice ] && echo yes || echo no)" no
check "unknown path" "$(c "${A[@]}" $U/nope)" 404
check "plain HTTP refused" "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:18443/ 2>/dev/null)" 000

# ---- one-time onboarding invites (docs/onboarding.md) ----
j() { python3 -I -c "import json,sys; d=json.load(open('body')); print(eval(sys.argv[1]))" "$1"; }
J=(-H 'Content-Type: application/json')
wgpub() { wg genkey | wg pubkey; }
ssh-keygen -q -t ed25519 -N '' -C studio -f studio
SSHPUB=$(cat studio.pub)
check "tunnel admin: unauthenticated /invites -> 401" "$(c $UA/invites)" 401
check "tunnel admin: wrong password -> 401" "$(c "${J[@]}" -d '{"password":"nope"}' $UA/admin/login)" 401
check "tunnel admin: login -> 200" "$(c "${J[@]}" -d '{"password":"correct horse"}' $UA/admin/login)" 200
STOK=$(j 'd["session_token"]')
check "tunnel admin: create listener invite -> 201" "$(c -H "Authorization: Bearer $STOK" "${J[@]}" -d '{"user":"sarah","role":"listener"}' $UA/invites)" 201
IID=$(j 'd["id"]'); IURI=$(j 'd["uri"]'); ISHARE=$(j 'd["share_url"]')
check "  invite URI starts with localbeat://join/" "$(echo "$IURI" | grep -c '^localbeat://join/')" 1
check "  invite share_url starts with landing page" "$(echo "$ISHARE" | grep -c '^https://jimbo-yo\.github\.io/LocalBeat/join#')" 1
check "  bootstrap peer added in 10.8.250.x" "$(grep -c "^# bootstrap: $IID$" wg0.conf)" 1
ITOK=$(python3 -I -c "import base64,json,sys; p=sys.argv[1].split('localbeat://join/')[1]; p+='='*(-len(p)%4); print(json.loads(base64.urlsafe_b64decode(p))['t'])" "$IURI")
check "tunnel admin: list invites shows it" "$(c -H "Authorization: Bearer $STOK" $UA/invites; j 'len(d)')" "2001"

WGP1=$(wgpub)
check "claim listener invite -> 200" "$(c "${J[@]}" -d '{"token":"'"$ITOK"'","wireguard_key":"'"$WGP1"'","device_kind":"phone","suggested_name":"Pixel 9"}' $UC/claim)" 200
check "  auto-named sarah-pixel-9" "$(j 'd["name"]')" "sarah-pixel-9"
check "  user is sarah" "$(j 'd["user"]')" "sarah"
check "tunnel admin: users lists sarah" "$(c -H "Authorization: Bearer $STOK" $UA/users; j '"sarah" in d')" "200True"
check "  idempotent retry with same WG key -> 200" "$(c "${J[@]}" -d '{"token":"'"$ITOK"'","wireguard_key":"'"$WGP1"'","device_kind":"phone","suggested_name":"Pixel 9"}' $UC/claim)" 200
check "  different WG key during grace -> 410" "$(c "${J[@]}" -d '{"token":"'"$ITOK"'","wireguard_key":"'$(wgpub)'","device_kind":"phone","suggested_name":"Pixel 9"}' $UC/claim)" 410
check "  DELETE /claim burns invite -> 204" "$(c -X DELETE -H "Authorization: Bearer $ITOK" $UC/claim)" 204
check "  bootstrap peer removed" "$(grep -c "^# bootstrap: $IID$" wg0.conf)" 0
check "  burned invite -> 404" "$(c "${J[@]}" -d '{"token":"'"$ITOK"'","wireguard_key":"'"$WGP1"'","device_kind":"phone"}' $UC/claim)" 404

# Admin invite rejected for phone without burning, then claimed by Studio.
check "create admin invite -> 201" "$(c -H "Authorization: Bearer $STOK" "${J[@]}" -d '{"user":"jim","role":"admin"}' $UA/invites)" 201
AIID=$(j 'd["id"]'); AIURI=$(j 'd["uri"]')
AITOK=$(python3 -I -c "import base64,json,sys; p=sys.argv[1].split('localbeat://join/')[1]; p+='='*(-len(p)%4); print(json.loads(base64.urlsafe_b64decode(p))['t'])" "$AIURI")
check "admin invite rejected for phone -> 400" "$(c "${J[@]}" -d '{"token":"'"$AITOK"'","wireguard_key":"'$(wgpub)'","device_kind":"phone","suggested_name":"Pixel"}' $UC/claim)" 400
check "admin invite claimed by studio -> 200" "$(c "${J[@]}" -d '{"token":"'"$AITOK"'","wireguard_key":"'$(wgpub)'","device_kind":"studio","suggested_name":"Surface","ssh_key":"'"$SSHPUB"'"}' $UC/claim)" 200
check "  has writer object" "$(j '"writer" in d and d["role"] == "admin"')" True
ADEV=$(j 'd["name"]')
check "  auto-named jim-surface" "$ADEV" "jim-surface"
check "  writer key added" "$(grep -c "localbeat-writer:$ADEV\$" authorized_keys)" 1
check "  ack admin invite -> 204" "$(c -X DELETE -H "Authorization: Bearer $AITOK" $UC/claim)" 204
check "people table says it sends rips" "$(c "${A[@]}" $U/; grep -c '<span class="pill warn">admin</span>' body)" "2001"
check "/users matches the server's users (sarah, jim)" "$(c -H "Authorization: Bearer $STOK" $UA/users; j 'd')" "200['jim', 'sarah']"
check "page Remove takes the writer key too" "$(c "${A[@]}" -d "csrf=$tok&name=$ADEV" $U/remove)" 303
check "  writer key gone" "$(grep -c "localbeat-writer:$ADEV\$" authorized_keys)" 0
check "  user line gone" "$(grep -c "$ADEV" users)" 0
check "set a device's user on the page" "$(c "${A[@]}" -d "csrf=$tok&name=sarah-pixel-9&user=sam" $U/user)" 200
check "  users file says so" "$(grep -c '^sam: sarah-pixel-9$' users)" 1

# Revoke unclaimed invite.
check "create invite to revoke -> 201" "$(c -H "Authorization: Bearer $STOK" "${J[@]}" -d '{"user":"alex","role":"listener"}' $UA/invites)" 201
RIID=$(j 'd["id"]')
check "revoke invite -> 204" "$(c -X DELETE -H "Authorization: Bearer $STOK" $UA/invites/$RIID)" 204
check "  revoked bootstrap peer gone" "$(grep -c "^# bootstrap: $RIID$" wg0.conf)" 0

# Web UI invite creation renders QR + share_url (plus LAN APK download QR).
check "web UI create invite -> 200" "$(c "${A[@]}" -d "csrf=$tok&user=sam" $U/invite/create)" 200
check "  web UI shows 2 QR SVGs and share_url" "$(grep -o '<svg' body | wc -l)$(grep -c 'https://jimbo-yo.github.io/LocalBeat/join#' body)" 21
check "APK download works without auth -> 200" "$(c $U/app/localbeat.apk)" 200
check "  APK body matches" "$(cat body)" "PK-fake-apk"

# Encrypted backup card + controls (when localbeat-backup is configured)
check "home page shows Encrypted backup card" "$(c "${A[@]}" $U/; grep -c 'Encrypted backup' body)" "2001"
check "  backup pause -> 200" "$(c "${A[@]}" -d "csrf=$tok" $U/backup/pause)" 200
check "  backup paused state shown" "$(grep -c '<b>paused</b>' body)" 1
check "  backup resume -> 200" "$(c "${A[@]}" -d "csrf=$tok" $U/backup/resume)" 200
check "  backup ok state shown" "$(grep -c '<b>ok</b>' body)" 1
check "  backup run -> 200" "$(c "${A[@]}" -d "csrf=$tok" $U/backup/run)" 200
check "  backup run started notice" "$(grep -c 'Backup started' body)" 1

kill $PID
echo "--- admin log:"; cat admin.log
echo "passed $pass, failed $fail"
cd; rm -rf "$T"
