#!/usr/bin/env bash
# Tests localbeat-admin against a scratch localbeat-people setup, as a normal
# user (no root, nothing real touched). Run on the Mac from ~/localbeat after
# copying localbeat-admin, localbeat-people and localbeat-writers there:
# bash test-admin.sh. Elsewhere: D=path/to/host bash host/test-admin.sh
# (needs wg, openssl, qrencode, curl, ssh-keygen, python3).
set -u
D=${D:-$HOME/localbeat}
T=$(mktemp -d); cd "$T"; umask 077
printf "[Interface]\nAddress = 10.8.0.1/24\nListenPort = 51820\nPrivateKey = %s\n" "$(wg genkey)" > wg0.conf
echo vpn.example.com > endpoint
mkdir music
ssh-keygen -q -t ed25519 -N '' -f hostkey
export WG_CONF=$T/wg0.conf ENDPOINT_FILE=$T/endpoint PEOPLE_DIR=$T/people USERS_FILE=$T/users NO_SYNC=1
export PEOPLE_CMD=$D/localbeat-people PASSWORD_FILE=$T/pw CERT=$T/c.crt KEY=$T/c.key
export WRITERS_CMD=$D/localbeat-writers KEYS_FILE=$T/authorized_keys LAN=192.168.1.0/24 LIBRARY=$T/music \
    RRSYNC=/bin/true MUSIC_DIR=$T/music HOST_KEY_FILE=$T/hostkey.pub REQUESTS_DIR=$T/requests INVITES_DIR=$T/invites APK_FILE=$T/test.apk
printf 'PK-fake-apk' > "$APK_FILE"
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

# ---- joining from LocalBeat Studio ----
j() { python3 -I -c "import json,sys; d=json.load(open('body')); print(eval(sys.argv[1]))" "$1"; }
J=(-H 'Content-Type: application/json')
join() { c "${J[@]}" -d "$1" $U/join; }
wgpub() { wg genkey | wg pubkey; }
ssh-keygen -q -t ed25519 -N '' -C studio -f studio
SSHPUB=$(cat studio.pub)
WG1=$(wgpub)
check "join: not JSON -> 415" "$(c -d 'name=x' $U/join)" 415
check "join: bad name -> 400" "$(join '{"name":"Bad Name","role":"listener","wireguard_key":"'$WG1'"}')" 400
check "join: bad key -> 400" "$(join '{"name":"carol","role":"listener","wireguard_key":"nope"}')" 400
check "join: admin needs an SSH key" "$(join '{"name":"dave","role":"admin","wireguard_key":"'$WG1'"}')" 400
check "join: listener carol" "$(join '{"name":"carol","role":"listener","computer":"carol-pc (Windows)","wireguard_key":"'$WG1'"}')" 201
CID=$(j 'd["id"]'); CTOK=$(j 'd["token"]'); CCODE=$(j 'd["code"]')
check "  code looks like ABC-DEF" "$(echo "$CCODE" | grep -cE '^[A-Z0-9]{3}-[A-Z0-9]{3}$')" 1
check "  request file private" "$(stat -c %a requests/$CID.json)" 600
check "  token not stored" "$(grep -cF -e "$CTOK" requests/$CID.json)" 0
check "status without token -> 404" "$(c $U/join/$CID)" 404
check "status, wrong token -> 404" "$(c -H 'Authorization: Bearer nope' $U/join/$CID)" 404
check "status: waiting" "$(c -H "Authorization: Bearer $CTOK" $U/join/$CID; j 'd["state"]')" "200waiting"
check "same name again -> 409" "$(join '{"name":"carol","role":"listener","wireguard_key":"'$(wgpub)'"}')" 409
check "join: admin dave" "$(join '{"name":"dave","role":"admin","computer":"surface","wireguard_key":"'$(wgpub)'","ssh_key":"'"$SSHPUB"'"}')" 201
DID=$(j 'd["id"]'); DTOK=$(j 'd["token"]')
check "join: admin erin" "$(join '{"name":"erin","role":"admin","wireguard_key":"'$(wgpub)'","ssh_key":"'"$SSHPUB"'"}')" 201
EID=$(j 'd["id"]'); ETOK=$(j 'd["token"]')
check "join: frank (to deny)" "$(join '{"name":"frank","role":"listener","wireguard_key":"'$(wgpub)'"}')" 201
FID=$(j 'd["id"]'); FTOK=$(j 'd["token"]')
for n in g1 g2; do join '{"name":"'$n'","role":"listener","wireguard_key":"'$(wgpub)'"}' >/dev/null; done
check "6th waiting -> 429" "$(join '{"name":"h1","role":"listener","wireguard_key":"'$(wgpub)'"}')" 429
c "${A[@]}" $U/ >/dev/null
check "page shows the requests with their codes" "$(grep -c "$CCODE" body)" 1
check "  admin request offers Approve as listener" "$(grep -o 'Approve as listener' body | wc -l)" 2
check "approve: wrong id -> 400" "$(c "${A[@]}" -d "csrf=$tok&name=carol&id=0000000000000000" $U/approve)" 400
check "approve: bad user -> 400" "$(c "${A[@]}" -d "csrf=$tok&name=carol&id=$CID&user=Bad%20User" $U/approve)" 400
check "approve carol as jim's device" "$(c "${A[@]}" -d "csrf=$tok&name=carol&id=$CID&user=jim" $U/approve)" 200
check "  users file: jim has carol" "$(grep -cx 'jim: carol' users)" 1
check "  her key in wg0.conf" "$(grep -cF "PublicKey = $WG1" wg0.conf)" 1
check "  no private key made here" "$(grep -c 'PrivateKey' wg0.conf)" 1
check "status: approved" "$(c -H "Authorization: Bearer $CTOK" $U/join/$CID; j 'd["state"]')" "200approved"
check "  tunnel address" "$(j 'd["tunnel"]["address"]')" "10.8.0.2/32"
check "  endpoint" "$(j 'd["tunnel"]["endpoint"]')" "vpn.example.com:51820"
check "  login = saved secret" "$(j 'd["music"]["secret"]')" "$(cat people/carol)"
check "  answer says whose" "$(j 'd["user"]')" jim
check "  a listener gets no writer" "$(j '"writer" in d')" False
check "  approving again -> 400" "$(c "${A[@]}" -d "csrf=$tok&name=carol&id=$CID" $U/approve)" 400
check "confirm (DELETE)" "$(c -X DELETE -H "Authorization: Bearer $CTOK" $U/join/$CID)" 204
check "  then gone" "$(c -H "Authorization: Bearer $CTOK" $U/join/$CID)" 404
check "approve dave (admin)" "$(c "${A[@]}" -d "csrf=$tok&name=dave&id=$DID" $U/approve)" 200
check "  writer key added" "$(grep -c 'localbeat-writer:dave$' authorized_keys)" 1
check "  limited to rsync" "$(grep 'localbeat-writer:dave$' authorized_keys | grep -c '^restrict,from="192.168.1.0/24",command="/bin/true -munge -no-del')" 1
c -H "Authorization: Bearer $DTOK" $U/join/$DID >/dev/null
check "  answer has the writer" "$(j 'd["role"] + " " + d["writer"]["host"]')" "admin 127.0.0.1"
check "  and the host key to pin" "$(j 'd["writer"]["known_hosts"].split()[1]')" ssh-ed25519
c "${A[@]}" $U/ >/dev/null
check "  listed as sending rips" "$(grep -c '<td>admin</td>' body)" 1
check "approve erin as listener" "$(c "${A[@]}" -d "csrf=$tok&name=erin&id=$EID&as=listener" $U/approve)" 200
check "  no writer key" "$(grep -c 'localbeat-writer:erin$' authorized_keys)" 0
c -H "Authorization: Bearer $ETOK" $U/join/$EID >/dev/null
check "  answer says listener" "$(j 'd["role"]')" listener
check "erin is a user of her own" "$(grep -c erin users)" 0
c "${A[@]}" $U/ >/dev/null
check "page lists jim as a user to pick" "$(grep -c '<option value="jim">' body)" 1
check "set erin as jim's device" "$(c "${A[@]}" -d "csrf=$tok&name=erin&user=jim" $U/user)" 200
check "  users file: jim has carol and erin" "$(grep -cx 'jim: carol erin' users)" 1
check "  move erin to sam" "$(c "${A[@]}" -d "csrf=$tok&name=erin&user=sam" $U/user)" 200
check "  jim: carol; sam: erin" "$(grep -cx 'jim: carol' users)$(grep -cx 'sam: erin' users)" 11
check "set user of no one -> 400" "$(c "${A[@]}" -d "csrf=$tok&name=nobody&user=jim" $U/user)" 400
check "list --tsv has the user" "$("$D/localbeat-people" list --tsv | awk -F'\t' '$1=="erin"{print $5}')" sam
check "join: a suggested user" "$(join '{"name":"gina","role":"listener","user":"jim","wireguard_key":"'$(wgpub)'"}')" 201
check "join: bad suggested user -> 400" "$(join '{"name":"hal","role":"listener","user":"Not OK","wireguard_key":"'$(wgpub)'"}')" 400
c "${A[@]}" $U/ >/dev/null
check "  suggestion filled in" "$(grep -c 'name="user" value="jim" list="users" placeholder="whose' body)" 1
check "deny frank" "$(c "${A[@]}" -d "csrf=$tok&name=frank&id=$FID" $U/deny)" 200
check "  status: denied" "$(c -H "Authorization: Bearer $FTOK" $U/join/$FID; j 'd["state"]')" "200denied"
check "  not added" "$(grep -c 'person: frank' wg0.conf)" 0
check "taken name -> 409" "$(join '{"name":"dave","role":"listener","wireguard_key":"'$(wgpub)'"}')" 409
check "removing dave drops his writer key" "$(c "${A[@]}" -d "csrf=$tok&name=dave" $U/remove)" 303
check "  key gone" "$(grep -c 'localbeat-writer:dave$' authorized_keys)" 0
check "removing erin drops her from the users file" "$(c "${A[@]}" -d "csrf=$tok&name=erin" $U/remove)" 303
check "  sam's line gone, jim's kept" "$(grep -c 'sam' users)$(grep -cx 'jim: carol' users)" 01

# ---- one-time onboarding invites (docs/onboarding.md) ----
check "tunnel admin: unauthenticated /invites -> 401" "$(c $UA/invites)" 401
check "tunnel admin: wrong password -> 401" "$(c "${J[@]}" -d '{"password":"nope"}' $UA/admin/login)" 401
check "tunnel admin: login -> 200" "$(c "${J[@]}" -d '{"password":"correct horse"}' $UA/admin/login)" 200
STOK=$(j 'd["session_token"]')
check "tunnel admin: users lists jim" "$(c -H "Authorization: Bearer $STOK" $UA/users; j '"jim" in d')" "200True"
check "tunnel admin: create listener invite -> 201" "$(c -H "Authorization: Bearer $STOK" "${J[@]}" -d '{"user":"sarah","role":"listener"}' $UA/invites)" 201
IID=$(j 'd["id"]'); IURI=$(j 'd["uri"]')
check "  invite URI starts with localbeat://join/" "$(echo "$IURI" | grep -c '^localbeat://join/')" 1
check "  bootstrap peer added in 10.8.250.x" "$(grep -c "^# bootstrap: $IID$" wg0.conf)" 1
ITOK=$(python3 -I -c "import base64,json,sys; p=sys.argv[1].split('localbeat://join/')[1]; p+='='*(-len(p)%4); print(json.loads(base64.urlsafe_b64decode(p))['t'])" "$IURI")
check "tunnel admin: list invites shows it" "$(c -H "Authorization: Bearer $STOK" $UA/invites; j 'len(d)')" "2001"

WGP1=$(wgpub)
check "claim listener invite -> 200" "$(c "${J[@]}" -d '{"token":"'"$ITOK"'","wireguard_key":"'"$WGP1"'","device_kind":"phone","suggested_name":"Pixel 9"}' $UC/claim)" 200
check "  auto-named sarah-pixel-9" "$(j 'd["name"]')" "sarah-pixel-9"
check "  user is sarah" "$(j 'd["user"]')" "sarah"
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
check "  ack admin invite -> 204" "$(c -X DELETE -H "Authorization: Bearer $AITOK" $UC/claim)" 204

# Revoke unclaimed invite.
check "create invite to revoke -> 201" "$(c -H "Authorization: Bearer $STOK" "${J[@]}" -d '{"user":"alex","role":"listener"}' $UA/invites)" 201
RIID=$(j 'd["id"]')
check "revoke invite -> 204" "$(c -X DELETE -H "Authorization: Bearer $STOK" $UA/invites/$RIID)" 204
check "  revoked bootstrap peer gone" "$(grep -c "^# bootstrap: $RIID$" wg0.conf)" 0

# Web UI invite creation renders QR + localbeat://join/ URI (plus APK download QR).
check "web UI create invite -> 200" "$(c "${A[@]}" -d "csrf=$tok&user=sam" $U/invite/create)" 200
check "  web UI shows QR SVGs and invite URI" "$(grep -c '<svg' body)$(grep -c 'localbeat://join/' body)" 21
check "APK download works without auth -> 200" "$(c $U/app/localbeat.apk)" 200
check "  APK body matches" "$(cat body)" "PK-fake-apk"

kill $PID
echo "--- admin log:"; cat admin.log
echo "passed $pass, failed $fail"
cd; rm -rf "$T"
