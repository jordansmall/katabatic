#!/usr/bin/env bash
# PROTOTYPE, wipe me: writes a fake State root with five Projects in different states, then keeps
# appending to the running Children's logs (and a box-built event a minute) so tailing is visible.
# usage: prototype-fake-state.sh <dir>     (runs until killed)
set -euo pipefail
root=${1:?usage: prototype-fake-state.sh <dir>}
rm -rf "$root"
mkdir -p "$root/events" "$root/applied" "$root/projects"/{spindrift,katabatic,dotfiles,weather-app,old-blog}/.spindrift/logs
root=$(cd "$root" && pwd)
T=$(date -u +%s)
at() { date -u -d "@$((T + $1))" +%FT%TZ; }
P="$root/projects"
EV="$root/events/$(date -u +%F).jsonl"
ev() { printf '{"schema":1,"at":"%s",%s}\n' "$(at "$1")" "$2" >>"$EV"; }

cat >"$root/applied/description.json" <<EOF
{"host":{"checkInterval":300,"child":{"turnBound":120},"lateMergeSweep":{"interval":600},
 "probe":{"baseInterval":60,"idleCeiling":600},"backingOff":{"ceiling":3600,"firstWait":300,"threshold":3},
 "awakeWindow":[],"timeZone":"Europe/London"},
 "projects":{"spindrift":{"enabled":true,"awakeWindow":[],"cap":null,"weight":2},
  "katabatic":{"enabled":true,"awakeWindow":[],"cap":2,"weight":1,"modelAccount":"work-max"},
  "dotfiles":{"enabled":true,"awakeWindow":[{"start":"18:00","end":"23:00","days":["sat","sun"]}],"cap":1,"weight":1},
  "weather-app":{"enabled":true,"awakeWindow":[],"cap":null,"weight":1},
  "old-blog":{"enabled":false}}}
EOF

clog() { echo "$P/$1/katabatic-child-$2.log"; }
plog() { echo "$P/$1/.spindrift/logs/issue-$2.log"; }

# --- history: finished Children -------------------------------------------------------------
for t in -3300 -3000 -2700 -2400 -2100 -1800 -1500 -1200 -900 -600 -300 -60; do
  for p in spindrift katabatic weather-app; do
    ev "$t" "\"event\":\"box-built\",\"project\":\"$p\",\"result\":\"passed\",\"output\":\"$P/$p/box-build$t.log\""
  done
done
ev -7200 '"event":"project-asleep","project":"dotfiles"'
ev -3550 '"event":"demand-changed","project":"spindrift","research":1,"work":4,"recover":0'
ev -3540 '"event":"demand-changed","project":"katabatic","research":0,"work":2,"recover":1'
ev -3530 '"event":"demand-changed","project":"weather-app","research":0,"work":1,"recover":0'

finished() { # project slot child kind issue start end outcome pr extra
  local p=$1 s=$2 c=$3 k=$4 i=$5 a=$6 b=$7 o=$8 pr=$9 x=${10}
  local cl; cl=$(clog "$p" "$c"); local pl; pl=$(plog "$p" "$i")
  printf '#%s [explore] reading the issue\n#%s [git] branch issue-%s\n#%s [commit] slice 1\n#%s done: %s\n' "$i" "$i" "$i" "$i" "$i" "$o" >"$cl"
  printf '{"type":"system","subtype":"init","model":"claude-opus-5-5"}\n{"type":"result","subtype":"success"}\n' >"$pl"
  ev "$a" "\"event\":\"child-started\",\"project\":\"$p\",\"slot\":$s,\"child\":$c,\"kind\":\"$k\",\"childLog\":\"$cl\",\"pin\":\"dda6afe9bb7cc529e10401d2a47877525714c2f0\",\"spindriftVersion\":\"0.40.0\""
  ev $((a + 5)) "\"event\":\"child-claimed\",\"project\":\"$p\",\"slot\":$s,\"child\":$c,\"issue\":\"$i\""
  ev $((a + 6)) "\"event\":\"box-started\",\"project\":\"$p\",\"slot\":$s,\"child\":$c,\"issue\":\"$i\",\"phase\":\"initial\",\"passLog\":\"$pl\""
  ev "$b" "\"event\":\"child-ended\",\"project\":\"$p\",\"slot\":$s,\"child\":$c,\"issue\":\"$i\",\"exit\":\"exited\",\"code\":0,\"outcome\":\"$o\"$pr$x,\"childLog\":\"$cl\",\"passLogs\":[\"$pl\"],\"stoppedOnRequest\":false"
}
finished spindrift 0 1 work 8512 -3500 -2650 complete ',"prUrl":"https://github.com/jordansmall/spindrift/pull/8513"' ',"why":"pull request opened"'
finished katabatic 1 2 recover 270 -3450 -3100 complete '' ',"recover":"landed"'
finished spindrift 2 3 research 8520 -3000 -2200 complete '' ''
finished katabatic 3 4 work 281 -2900 -1300 complete ',"prUrl":"https://github.com/jordansmall/katabatic/pull/283"' ''
for n in 0 1 2; do # weather-app keeps failing
  c=$((5 + n)); a=$((-2600 + n * 700))
  cl=$(clog weather-app $c)
  printf 'launcher: box start failed: exit status 125\n' >"$cl"
  ev "$a" "\"event\":\"child-started\",\"project\":\"weather-app\",\"slot\":4,\"child\":$c,\"kind\":\"work\",\"childLog\":\"$cl\",\"pin\":\"0a1b2c3d\",\"spindriftVersion\":\"0.39.2\""
  ev $((a + 40)) "\"event\":\"child-ended\",\"project\":\"weather-app\",\"slot\":4,\"child\":$c,\"exit\":\"exited\",\"code\":1,\"reason\":\"failed\",\"childLog\":\"$cl\",\"passLogs\":[],\"stoppedOnRequest\":false"
done
ev -1160 '"event":"backing-off","project":"weather-app"'
finished spindrift 5 8 work 8530 -1250 -700 failed '' ',"note":"budget-exhausted","why":"ran out of turns"'

# --- running Children ------------------------------------------------------------------------
running() { # project slot child kind issue start [claimed]
  local p=$1 s=$2 c=$3 k=$4 i=$5 a=$6
  local cl; cl=$(clog "$p" "$c")
  : >"$cl"
  ev "$a" "\"event\":\"child-started\",\"project\":\"$p\",\"slot\":$s,\"child\":$c,\"kind\":\"$k\",\"childLog\":\"$cl\",\"pin\":\"dda6afe9bb7cc529e10401d2a47877525714c2f0\",\"spindriftVersion\":\"0.40.0\""
  if [[ -n $i ]]; then
    local pl; pl=$(plog "$p" "$i"); : >"$pl"
    ev $((a + 5)) "\"event\":\"child-claimed\",\"project\":\"$p\",\"slot\":$s,\"child\":$c,\"issue\":\"$i\""
    ev $((a + 6)) "\"event\":\"box-started\",\"project\":\"$p\",\"slot\":$s,\"child\":$c,\"issue\":\"$i\",\"phase\":\"initial\",\"passLog\":\"$pl\""
  fi
}
running spindrift 0 10 work 8539 -1380
running katabatic 1 11 work 284 -2460
ev -480 '"event":"waiting-out-a-limit","project":"katabatic","slot":1,"child":11,"issue":"284","reset":"'"$(at 720)"'"'
ev -480 '"event":"model-account-limited","account":"work-max"'
running spindrift 3 12 research 8601 -360
ev -420 '"event":"demand-changed","project":"spindrift","research":1,"work":3,"recover":0'
running spindrift 2 13 work '' -40
# the second Box of 8539: a review phase
ev -300 "\"event\":\"box-started\",\"project\":\"spindrift\",\"slot\":0,\"child\":10,\"issue\":\"8539\",\"phase\":\"review\",\"passLog\":\"$P/spindrift/.spindrift/logs/issue-8539-review.log\""
: >"$P/spindrift/.spindrift/logs/issue-8539-review.log"

claimed=0
# A time that recurs every <period> seconds, <offset> seconds into the cycle, as of now: keeps the
# "asked"/"ended" stamps moving the way a live Katabatic would.
cyc() { local s; s=$(date -u +%s); date -u -d "@$(( s - ((s - T + $2) % $1) ))" +%FT%TZ; }
status() {
  local now; now=$(date -u +%FT%TZ)
  local turn='{"child":13,"since":"'"$(at -40)"'"}' c13='"issue":null,"claimed":null'
  if ((claimed)); then turn=null; c13='"issue":"8544","claimed":"'"$(at 60)"'"'; fi
  cat >"$root/status.json.tmp" <<EOF
{"schema":1,"at":"$now",
 "katabatic":{"spindriftVersion":"0.40.0","configurationRevision":"466aa064ee2a102da00cbc5ae1df61eaa022b5ac",
  "build":"/nix/store/a44wfwdf1flab5332d6zfppmg7cqdqjp-katabatic-configuration",
  "applied":{"build":"/nix/store/a44wfwdf1flab5332d6zfppmg7cqdqjp-katabatic-configuration","at":"$(at -9000)"},
  "replacement":null,"logRemoval":{"days":60}},
 "pool":{"size":6,"slots":[
  {"slot":0,"state":"busy","project":"spindrift","child":10},
  {"slot":1,"state":"busy","project":"katabatic","child":11},
  {"slot":2,"state":"busy","project":"spindrift","child":13},
  {"slot":3,"state":"busy","project":"spindrift","child":12},
  {"slot":4,"state":"idle"},{"slot":5,"state":"idle"}],
  "startingTurn":$turn},
 "children":[
  {"child":10,"project":"spindrift","slot":0,"kind":"work","issue":"8539","started":"$(at -1380)","claimed":"$(at -1375)","pin":"dda6afe9","spindriftVersion":"0.40.0","configurationRevision":"466aa064","waiting":null},
  {"child":11,"project":"katabatic","slot":1,"kind":"work","issue":"284","started":"$(at -2460)","claimed":"$(at -2455)","pin":"edb6a3e0","spindriftVersion":"0.40.0","configurationRevision":"466aa064","waiting":{"reset":"$(at 720)"}},
  {"child":12,"project":"spindrift","slot":3,"kind":"research","issue":"8601","started":"$(at -360)","claimed":"$(at -355)","pin":"dda6afe9","spindriftVersion":"0.40.0","configurationRevision":"466aa064","waiting":null},
  {"child":13,"project":"spindrift","slot":2,"kind":"work",$c13,"started":"$(at -40)","pin":"dda6afe9","spindriftVersion":"0.40.0","configurationRevision":"466aa064","waiting":null}],
 "leftovers":[],
 "projects":[
  {"name":"dotfiles","enabled":true,"asleep":true,"held":[],"probeFailed":false,"probeIntervalSeconds":60,"sweepFailing":false,
   "lastSweep":{"ended":"$(at -7300)","succeeded":true,"skippedLogs":[]},"backingOff":null,"running":0,"olderBuildChildren":[],
   "demand":{"recover":{"count":0,"asked":"$(at -7250)","failed":false},"research":{"count":0,"asked":"$(at -7250)","failed":false},"work":{"count":2,"asked":"$(at -7250)","failed":false}},
   "externalBlockers":[],"heldOnRoute":0,"pin":"77aa0912","spindriftVersion":"0.40.0"},
  {"name":"katabatic","enabled":true,"asleep":false,"held":[{"cause":"model-account","account":"work-max"}],"probeFailed":false,"probeIntervalSeconds":60,"sweepFailing":false,
   "lastSweep":{"ended":"$(cyc 600 250)","succeeded":true,"skippedLogs":[]},"backingOff":null,"running":1,"olderBuildChildren":[],
   "demand":{"recover":{"count":1,"asked":"$(cyc 60 25)","failed":false},"research":{"count":0,"asked":"$(cyc 60 25)","failed":false},"work":{"count":1,"asked":"$(cyc 60 25)","failed":false}},
   "externalBlockers":[{"issue":"#290","blocker":"jordansmall/spindrift#8601","project":"spindrift","state":"open"}],"heldOnRoute":2,"pin":"edb6a3e0b97d65f42c1d40b655be41d4888cc247","spindriftVersion":"0.40.0"},
  {"name":"old-blog","enabled":false,"asleep":false,"held":[],"probeFailed":false,"probeIntervalSeconds":null,"sweepFailing":false,"lastSweep":null,"backingOff":null,"running":0,"olderBuildChildren":[],"demand":{},"externalBlockers":[],"heldOnRoute":0,"pin":null,"spindriftVersion":null},
  {"name":"spindrift","enabled":true,"asleep":false,"held":[],"probeFailed":false,"probeIntervalSeconds":60,"sweepFailing":false,
   "lastSweep":{"ended":"$(cyc 600 130)","succeeded":true,"skippedLogs":[]},"backingOff":null,"running":3,"olderBuildChildren":[],
   "demand":{"recover":{"count":0,"asked":"$(cyc 60 40)","failed":false},"research":{"count":1,"asked":"$(cyc 60 40)","failed":false},"work":{"count":3,"asked":"$(cyc 60 40)","failed":false}},
   "externalBlockers":[],"heldOnRoute":0,"pin":"dda6afe9bb7cc529e10401d2a47877525714c2f0","spindriftVersion":"0.40.0"},
  {"name":"weather-app","enabled":true,"asleep":false,"held":[],"probeFailed":false,"probeIntervalSeconds":240,"sweepFailing":true,
   "lastSweep":{"ended":"$(cyc 600 400)","succeeded":false,"skippedLogs":[]},"backingOff":{"failures":3,"nextTrial":"$(at 540)"},"running":0,"olderBuildChildren":[],
   "demand":{"recover":{"count":0,"asked":"$(cyc 240 150)","failed":false},"research":{"count":0,"asked":"$(cyc 240 150)","failed":false},"work":{"count":1,"asked":"$(cyc 240 150)","failed":false}},
   "externalBlockers":[],"heldOnRoute":0,"pin":"0a1b2c3d4e5f","spindriftVersion":"0.39.2"}]}
EOF
  mv "$root/status.json.tmp" "$root/status.json"
}
status
echo "prototype-fake-state: wrote $root; feeding logs (Ctrl-C to stop)"

words=(explore git commit test review docs)
n=0
while true; do
  n=$((n + 1))
  w=${words[$((n % 6))]}
  printf '#8539 [%s] step %d: %s\n' "$w" "$n" "$(date -u +%T)" >>"$(clog spindrift 10)"
  printf '#8601 [explore] reading file %d of the research notes\n' "$n" >>"$(clog spindrift 12)"
  printf '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test --test program %d","description":"Run tests"}}]}}\n{"type":"user","message":{"content":[{"type":"tool_result","content":"test result: ok. %d passed"}]}}\n' "$n" "$n" >>"$P/spindrift/.spindrift/logs/issue-8539-review.log"
  printf '{"type":"assistant","message":{"content":[{"type":"text","text":"Reading spindrift docs, section %d."}]}}\n' "$n" >>"$(plog spindrift 8601)"
  if ((n % 10 == 0)); then printf '#284 still waiting out a limit; reset %s\n' "$(at 720)" >>"$(clog katabatic 11)"; fi
  if ((n == 3)); then printf 'launcher: started, waiting for the starting turn\nlauncher: probing for work\n' >>"$(clog spindrift 13)"; fi
  if (( (n + 60) % 300 == 0 )); then
    for p in spindrift katabatic weather-app; do
      printf '{"schema":1,"at":"%s","event":"box-built","project":"%s","result":"passed","output":"%s"}\n' "$(date -u +%FT%TZ)" "$p" "$P/$p/box-build-live-$n.log" >>"$EV"
    done
  fi
  if ((n == 60)); then
    claimed=1
    printf 'launcher: claimed #8544\n#8544 [explore] reading the issue\n' >>"$(clog spindrift 13)"
    : >"$(plog spindrift 8544)"
    printf '{"schema":1,"at":"%s","event":"child-claimed","project":"spindrift","slot":2,"child":13,"issue":"8544"}\n{"schema":1,"at":"%s","event":"box-started","project":"spindrift","slot":2,"child":13,"issue":"8544","phase":"initial","passLog":"%s"}\n' "$(at 60)" "$(at 61)" "$(plog spindrift 8544)" >>"$EV"
    status
  fi
  if ((n > 60)); then printf '{"type":"assistant","message":{"content":[{"type":"text","text":"Looking at step %d of #8544."}]}}\n' "$n" >>"$(plog spindrift 8544)"; printf '#8544 [explore] step %d\n' "$n" >>"$(clog spindrift 13)"; fi
  if ((n % 5 == 0)); then status; fi
  sleep 1
done
