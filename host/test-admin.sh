#!/usr/bin/env bash
# Tests localbeat-admin against a scratch localbeat-people setup, as a normal
# user (no root, nothing real touched). Run on the Mac from ~/localbeat after
# copying localbeat-admin and localbeat-people there: bash test-admin.sh
set -u
T=$(mktemp -d); cd "$T"; umask 077
printf "[Interface]\nAddress = 10.8.0.1/24\nListenPort = 51820\nPrivateKey = %s\n" "$(wg genkey)" > wg0.conf
echo vpn.example.com > endpoint
export WG_CONF=$T/wg0.conf ENDPOINT_FILE=$T/endpoint PEOPLE_DIR=$T/people NO_SYNC=1
export PEOPLE_CMD=~/localbeat/localbeat-people PASSWORD_FILE=$T/pw CERT=$T/c.crt KEY=$T/c.key
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj /CN=test \
    -keyout c.key -out c.crt 2>/dev/null
python3 -I -c "import importlib.util as u, importlib.machinery as m; l=m.SourceFileLoader('a','$HOME/localbeat/localbeat-admin'); mod=u.module_from_spec(u.spec_from_loader('a',l)); l.exec_module(mod); open('$T/pw','w').write(mod.hash_password('correct horse')+chr(10))"
python3 -I ~/localbeat/localbeat-admin serve --listen 127.0.0.1:18443 2>admin.log &
PID=$!; sleep 1
U=https://127.0.0.1:18443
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
kill $PID
echo "--- admin log:"; cat admin.log
echo "passed $pass, failed $fail"
cd; rm -rf "$T"
