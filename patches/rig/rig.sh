#!/bin/bash
# Non-production loopback rig (2026-11-13, cold-tier master hang): 3 masters + 2 volume servers, all as transient user units on one machine.
#   rig.sh pinned|check|sigstop|guard <master-weed> <volume-weed> [seconds]
# <master-weed> must be a build WITH rig/master-hang-hook.patch (see README.md); <volume-weed> is the build under test (with or without
# volume-heartbeat-liveness.patch). RIG_DIR (default /dev/shm/seaweedfs-cw-rig) holds data and logs and is left behind: delete it with
# `find $RIG_DIR -delete` when done. SWFS_GUARD / SWFS_HEALTH are the paths of cswd's roles/seaweedfs_volume/files/swfs-master-guard.py
# and swfs-health.py; the scenario `check` also needs rigcheck.py (next to this script).
#   pinned    the first master in the volume servers' -mserver list is a hung follower: do the volume servers reach the leader?
#   check     like pinned, plus swfs-health's cluster check before (red) and after (green) the recovery
#   sigstop   a frozen follower, then a frozen leader (the transport stops too, so gRPC keepalive ends the streams after ~80 s)
#   guard     three guards (one per master): a hung follower is restarted, a degraded cluster is left alone
set -u
SCEN=$1; MBIN=$2; VBIN=$3; T=${4:-150}
R=${RIG_DIR:-/dev/shm/seaweedfs-cw-rig}
HERE=$(cd "$(dirname "$0")" && pwd)
HEALTH=${SWFS_HEALTH:-}
MP=(19301 19302 19303); VP=(19401 19402)
PEERS=127.0.0.1:19301,127.0.0.1:19302,127.0.0.1:19303
GUARD=${SWFS_GUARD:-}
log() { echo "$(date -u +%H:%M:%S) $*"; }
run_unit() { # name logfile cmd...
  local n=$1 lf=$2; shift 2
  systemd-run --user -q --unit="$n" --collect -p Restart=always -p RestartSec=3 -p TimeoutStopSec=5 -p KillSignal=SIGKILL \
    --setenv=HOME=$R/home --setenv=GOTRACEBACK=all --setenv=WEED_RIG_MASTER_HANG=$R/hang-$n -p StandardOutput=append:$lf -p StandardError=append:$lf "$@"
}
setup() { mkdir -p $R/home $R/log $R/m{0,1,2} $R/v{0,1}; head -c 300000 /dev/urandom > $R/payload; }
start_masters() {
  for i in 0 1 2; do
    run_unit coldrig-m$i $R/log/m$i.log $MBIN -logtostderr master -telemetry=false -ip=127.0.0.1 -ip.bind=127.0.0.1 -port=${MP[$i]} -port.grpc=$((MP[$i]+10000)) \
      -mdir=$R/m$i -volumeSizeLimitMB=32 -defaultReplication=000 -volumePreallocate=false -whiteList=127.0.0.1 -peers=$PEERS
  done
}
start_volumes() { # mserver list in $1
  for j in 0 1; do
    run_unit coldrig-v$j $R/log/v$j.log $VBIN -logtostderr volume -ip=127.0.0.1 -ip.bind=127.0.0.1 -port=${VP[$j]} -port.grpc=$((VP[$j]+10000)) \
      -dir=$R/v$j -max=8 -mserver=$1 -dataCenter=dc1 -rack=r$j -minFreeSpace=1GiB
  done
}
leader_port() { # port of the raft leader as seen by a responsive master
  for p in "${MP[@]}"; do
    l=$(curl -s -m 2 http://127.0.0.1:$p/cluster/status | jq -r '.Leader // empty' 2>/dev/null)
    [ -n "$l" ] && { echo "$l" | sed -E 's/^[^:]+:([0-9]+).*/\1/'; return; }
  done
}
nodes() { curl -s -m 3 http://127.0.0.1:$1/dir/status | jq '[.Topology.DataCenters[]?.Racks[]?.DataNodes[]?] | length' 2>/dev/null || echo "?"; }
write_one() { # leader port -> 0 when assign + upload + read-back works
  local a fid url
  a=$(curl -s -m 5 "http://127.0.0.1:$1/dir/assign") || return 1
  fid=$(echo "$a" | jq -r '.fid // empty'); url=$(echo "$a" | jq -r '.url // empty')
  [ -n "$fid" ] || return 1
  curl -s -m 10 -F file=@$R/payload "http://$url/$fid" | jq -e '.size' >/dev/null || return 1
  curl -s -m 10 "http://$url/$fid" | cmp -s - $R/payload
}
write_batch() { local ok=0 n=${2:-10}; for i in $(seq $n); do write_one $1 && ok=$((ok+1)); done; echo "$ok/$n"; }
wait_leader() { for i in $(seq 60); do lp=$(leader_port); [ -n "$lp" ] && { echo $lp; return; }; sleep 1; done; }
mainpid() { systemctl --user show -p MainPID --value $1.service; }
teardown() {
  for u in coldrig-g0 coldrig-g1 coldrig-g2 coldrig-v0 coldrig-v1 coldrig-m0 coldrig-m1 coldrig-m2; do systemctl --user stop $u.service 2>/dev/null; done
  sleep 1
}
timeline() { # seconds, leader-port-fn
  local t0=$SECONDS first=""
  while [ $((SECONDS-t0)) -lt $1 ]; do
    lp=$(leader_port); n=$([ -n "$lp" ] && nodes $lp || echo "-")
    [ -z "$first" ] && [ "$n" = "2" ] && first=$((SECONDS-t0))
    log "t=$((SECONDS-t0))s leader=${lp:--} nodes=$n"
    sleep 10
  done
  echo "FIRST_2_NODES=${first:-never}"
}
trap teardown EXIT
setup; start_masters
LP=$(wait_leader); log "masters up, leader port $LP"
case $SCEN in
pinned)
  H=""; for i in 0 1 2; do [ "${MP[$i]}" != "$LP" ] && { H=$i; break; }; done
  echo $(mainpid coldrig-m$H) > $R/hang-coldrig-m$H; sleep 1
  log "hung follower: m$H (port ${MP[$H]}) pid $(mainpid coldrig-m$H); /cluster/status there: $(curl -s -m 3 -o /dev/null -w '%{http_code}' http://127.0.0.1:${MP[$H]}/cluster/status) (000 = no answer)"
  LIST=127.0.0.1:${MP[$H]}; for i in 0 1 2; do [ $i != $H ] && LIST=$LIST,127.0.0.1:${MP[$i]}; done
  start_volumes $LIST; log "volume servers started with -mserver=$LIST ($VBIN)"
  timeline $T
  LP=$(leader_port); log "writes through the leader: $(write_batch $LP 10)"
  for j in 0 1; do grep -h -E 'dropping its heartbeat|Heartbeat to|found a new master|found new master' $R/log/v$j.log | cut -c1-200 | tail -n 4 | sed "s/^/v$j: /"; done ;;
check)
  H=""; for i in 0 1 2; do [ "${MP[$i]}" != "$LP" ] && { H=$i; break; }; done
  echo $(mainpid coldrig-m$H) > $R/hang-coldrig-m$H; sleep 1
  LIST=127.0.0.1:${MP[$H]}; for i in 0 1 2; do [ $i != $H ] && LIST=$LIST,127.0.0.1:${MP[$i]}; done
  log "hung follower m$H; masters for the shell: $LIST"
  start_volumes $LIST; sleep 25
  log "RED expected (volume servers pinned, leader has no nodes):"; python3 -I $HERE/rigcheck.py "$HEALTH" "$VBIN" "$LIST" 40
  t0=$SECONDS; while [ $((SECONDS-t0)) -lt $T ]; do lp=$(leader_port); n=$([ -n "$lp" ] && nodes $lp || echo "-"); [ "$n" = "2" ] && break; sleep 5; done
  log "recovered after $((SECONDS-t0+25))s from the volume-server start: nodes=$n; writes $(write_batch $lp 10)"
  log "GREEN expected:"; python3 -I $HERE/rigcheck.py "$HEALTH" "$VBIN" "$LIST" 40 ;;
sigstop)
  start_volumes 127.0.0.1:19301,127.0.0.1:19302,127.0.0.1:19303; sleep 20
  LP=$(leader_port); log "healthy: nodes=$(nodes $LP) writes $(write_batch $LP 10)"
  F=""; for i in 0 1 2; do [ "${MP[$i]}" != "$LP" ] && { F=$i; break; }; done
  FP=$(mainpid coldrig-m$F); kill -STOP $FP; log "SIGSTOP follower m$F (pid $FP)"; sleep 25
  LP=$(leader_port); log "with a frozen follower: leader=$LP nodes=$(nodes $LP) writes $(write_batch $LP 10)"
  kill -CONT $FP; sleep 10
  for i in 0 1 2; do [ "${MP[$i]}" == "$LP" ] && L=$i; done
  LPID=$(mainpid coldrig-m$L); kill -STOP $LPID; log "SIGSTOP LEADER m$L (pid $LPID)"
  t0=$SECONDS; back=""
  while [ $((SECONDS-t0)) -lt $T ]; do
    nl=$(leader_port); n=$([ -n "$nl" ] && nodes $nl || echo "-"); w=$([ "$n" = "2" ] && write_batch $nl 3 || echo "-")
    [ -z "$back" ] && [ "$n" = "2" ] && back=$((SECONDS-t0))
    log "t=$((SECONDS-t0))s leader=${nl:--} nodes=$n writes=$w"; sleep 8
  done
  kill -CONT $LPID; echo "NODES_BACK_AFTER=${back:-never}" ;;
guard)
  start_volumes 127.0.0.1:19301,127.0.0.1:19302,127.0.0.1:19303; sleep 15
  for i in 0 1 2; do
    run_unit coldrig-g$i $R/log/g$i.log python3 $GUARD --unit coldrig-m$i.service --masters $PEERS --self-ip 127.0.0.1:${MP[$i]} \
      --interval 3 --timeout 3 --down 15 --stagger 3 --cooldown 120 --quit-wait 10 --start-wait 60 --state $R/g$i.json
  done
  sleep 8; LP=$(leader_port); log "healthy: leader=$LP nodes=$(nodes $LP) writes $(write_batch $LP 10); guard logs: $(cat $R/log/g*.log | wc -l) line(s)"
  H=""; for i in 0 1 2; do [ "${MP[$i]}" != "$LP" ] && { H=$i; break; }; done
  OLD=$(mainpid coldrig-m$H); echo $OLD > $R/hang-coldrig-m$H
  log "HANG follower m$H pid $OLD; /cluster/status: $(curl -s -m 3 -o /dev/null -w '%{http_code}' http://127.0.0.1:${MP[$H]}/cluster/status)"
  t0=$SECONDS
  while [ $((SECONDS-t0)) -lt $T ]; do
    NEW=$(mainpid coldrig-m$H); c=$(curl -s -m 3 -o /dev/null -w '%{http_code}' http://127.0.0.1:${MP[$H]}/cluster/status)
    lp=$(leader_port); log "t=$((SECONDS-t0))s m$H pid=$NEW status=$c leader=${lp:--} writes $([ -n "$lp" ] && write_batch $lp 3 || echo -)"
    [ "$NEW" != "$OLD" ] && [ "$c" = "200" ] && break
    sleep 5
  done
  log "goroutine dump in m$H.log: $(grep -c -E "^goroutine [0-9]+ " $R/log/m$H.log) goroutines, 'SIGQUIT' lines: $(grep -c 'SIGQUIT' $R/log/m$H.log)"
  echo "--- guard m$H log"; cat $R/log/g$H.log | cut -c1-220
  # second case: two masters silent at once -> the survivor-less cluster must NOT be restarted by a guard
  sleep 5; LP=$(leader_port); log "second case: hang the other two followers' peers: expect 'skip' (not enough healthy others)"
  for i in 0 1 2; do [ "${MP[$i]}" != "$LP" ] && [ "$i" != "$H" ] && O=$i; done
  echo $(mainpid coldrig-m$H) > $R/hang-coldrig-m$H; echo $(mainpid coldrig-m$O) > $R/hang-coldrig-m$O
  sleep 45; for i in $H $O; do echo "--- guard g$i tail"; tail -n 4 $R/log/g$i.log | cut -c1-220; done
  log "pids now: m$H=$(mainpid coldrig-m$H) m$O=$(mainpid coldrig-m$O) (unchanged = no restart)" ;;
esac
