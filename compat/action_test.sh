#!/usr/bin/env bash
# Runs the installer and the Action's script the way a GitHub runner would,
# against a real Postgres, with `gh` replaced by a recorder.
set -euo pipefail
cd "$(dirname "$0")/.."
net=querk-act-$$ pg=querk-act-pg-$$
trap 'docker rm -f $pg >/dev/null 2>&1; docker network rm $net >/dev/null 2>&1' EXIT
docker network create --internal "$net" >/dev/null
docker run -d --rm --name "$pg" --network "$net" -e POSTGRES_PASSWORD='p@ss:w/rd' postgres:17 >/dev/null
docker run --rm -i --network "$net" -v "$PWD:/act:ro" -e HOSTPG="$pg" postgres:17 bash -s <<'IN'
set -euo pipefail
export DATABASE_URL="postgres://postgres:p%40ss%3Aw%2Frd@$HOSTPG/postgres"
for _ in $(seq 60); do psql "$DATABASE_URL" -qc 'select 1' >/dev/null 2>&1 && break; sleep 1; done; sleep 2
open=0
say() { [ $open = 0 ] || { echo FAILED; exit 1; }; open=1; printf '%-58s' "$1"; }
ok() { open=0; echo ok; }
# No network in here, so curl and jq are tiny stand-ins and gh records its calls.
mkdir -p /stub /tmp/work/queries; export PATH=/stub:$PATH
printf '#!/bin/bash\nf=${2#file://}; cp "$f" "$4"\n' >/stub/curl
printf '#!/bin/bash\necho 12\n' >/stub/jq
printf '#!/bin/bash\necho "$*" >>/tmp/gh.log\n[[ "$*" == *--paginate* ]] && cat /tmp/existing 2>/dev/null; exit 0\n' >/stub/gh
chmod +x /stub/*
export RUNNER_TEMP=/tmp/rt GITHUB_STEP_SUMMARY=/tmp/summary.md GITHUB_EVENT_PATH=/tmp/ev.json GITHUB_REPOSITORY=o/r GH_TOKEN=x
mkdir -p $RUNNER_TEMP; echo '{"pull_request":{"number":12}}' >/tmp/ev.json
export IN_PATHS=queries IN_ANALYZE=true IN_RATIO=1.5 IN_STRICT=false IN_COMMENT=true QUERK_API_KEY=

say "installer puts a working binary in place"
QUERK_DL=file:///act/dist sh /act/scripts/install.sh $RUNNER_TEMP/querk-bin >/dev/null
export QUERK_BIN=$RUNNER_TEMP/querk-bin/querk; $QUERK_BIN version | grep -q 'querk 0' && ok
say "installer refuses a changed download"
mkdir -p /tmp/bad; cp -r /act/dist/* /tmp/bad/; for f in /tmp/bad/v*/*.gz; do echo x >>"$f"; done
! QUERK_DL=file:///tmp/bad sh /act/scripts/install.sh /tmp/no >/dev/null 2>&1 && [ ! -e /tmp/no/querk ] && ok

cd /tmp/work
psql "$DATABASE_URL" -q -v ON_ERROR_STOP=1 -c "CREATE TABLE o (id int primary key, customer int, note text); INSERT INTO o SELECT g, g%5000, md5(g::text) FROM generate_series(1,300000) g; CREATE INDEX o_c ON o (customer);" -c "VACUUM ANALYZE o"
echo "SELECT * FROM o WHERE customer = 42;" >queries/by_customer.sql
run() { code=0; bash /act/scripts/action.sh >/tmp/out 2>&1 || code=$?; [ "$code" = "$1" ] || { echo "exit $code, wanted $1"; cat /tmp/out; exit 1; }; }

say "first run without a baseline passes and says so"; run 0; grep -q 'No baseline' $RUNNER_TEMP/querk.md && ok
$QUERK_BIN check --analyze --update queries >/dev/null
say "unchanged plan passes"; run 0; grep -q '| Same |' $RUNNER_TEMP/querk.md && ok
psql "$DATABASE_URL" -qc 'DROP INDEX o_c'
say "dropped index fails the job"; run 1; grep -q '| Worse |' $RUNNER_TEMP/querk.md && grep -q 'CREATE INDEX CONCURRENTLY idx_o_customer' $RUNNER_TEMP/querk.md && ok
say "posts a comment, then updates the same one"; grep -q 'POST repos/o/r/issues/12/comments' /tmp/gh.log; echo 99 >/tmp/existing; run 1; grep -q 'PATCH repos/o/r/issues/comments/99' /tmp/gh.log && ok
say "estimates only also catches it"; $QUERK_BIN check --update queries >/dev/null; psql "$DATABASE_URL" -qc 'CREATE INDEX o_c ON o (customer)'; $QUERK_BIN check --update queries >/dev/null; psql "$DATABASE_URL" -qc 'DROP INDEX o_c'; IN_ANALYZE=false run 1; ok
say "a file with two statements is refused, nothing runs"; echo "SELECT 1; COMMIT; DROP TABLE o;" >queries/evil.sql; run 2; psql "$DATABASE_URL" -Atc 'select count(*) from o' | grep -q 300000 && ok
say "tricks that hide a second statement are refused"; for q in 'select 1 as a$$x$ ; commit; drop table o; --$x$' $'select 1 -- note\r; commit; drop table o; --' 'select $$a$$$$'"'"'$$; commit; drop table o; --'"'"; do printf '%s' "$q" >queries/evil.sql; run 2; done; psql "$DATABASE_URL" -Atc 'select count(*) from o' | grep -q 300000 && ok
say "the server refuses a second statement by itself"; e=$(psql "$DATABASE_URL" -X -v ON_ERROR_STOP=1 -c "SET querk.q = 'EXPLAIN SELECT 1; DROP TABLE o'" -c "DO \$\$ DECLARE r record; BEGIN FOR r IN EXECUTE current_setting('querk.q') LOOP END LOOP; END \$\$" 2>&1 || true); echo "$e" | grep -q multi-query && psql "$DATABASE_URL" -Atc 'select count(*) from o' | grep -q 300000 && ok
say "not reaching querk.io doesn't fail the build"; rm queries/evil.sql; $QUERK_BIN check --update queries >/dev/null; QUERK_API=http://127.0.0.1:9 QUERK_API_KEY=qk_x run 0; grep -q 'not saved to querk.io' /tmp/out && ok
say "psql commands in a file never run"; printf 'SELECT 1\n\\! touch /tmp/pwned\n' >queries/evil.sql; run 2; [ ! -e /tmp/pwned ] && ok
say "writes are blocked while measuring"; echo "DELETE FROM o" >queries/evil.sql; run 2; grep -q 'read-only' /tmp/out; psql "$DATABASE_URL" -Atc 'select count(*) from o' | grep -q 300000 && ok
rm queries/evil.sql
say "paths are data, not shell"; IN_PATHS='$(touch /tmp/pwned2)' run 2; [ ! -e /tmp/pwned2 ] && ok
say "password stays out of the process list"; echo "SELECT pg_sleep(2)" >queries/slow.sql; ($QUERK_BIN check --analyze queries/slow.sql >/dev/null 2>&1 &); sleep 1; ps=$(cat /proc/[0-9]*/cmdline 2>/dev/null | tr '\0' ' '); [[ "$ps" == *pg_sleep* && "$ps" != *'p%40ss'* && "$ps" != *'p@ss'* ]] && ok
[ $open = 0 ] || { echo FAILED; exit 1; }
IN
