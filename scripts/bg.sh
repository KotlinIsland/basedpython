#!/bin/bash
# start a long job and wait for it across several turns, without burning the
# 600-second command bound on a wait that answers nothing
#
# a build, a test run or a sweep outlives the bound the tool harness puts on one
# command, so it has to run in the background and be polled. hand-rolled polling
# has been measured as **the single largest cost in this work**: across five
# agents and 12h27m of wall time, 7h13m went into `sleep`/`until` loops against
# 43m of `cargo build`. 3h of that was loops that ran to the bound and returned
# nothing, and 2h was loops that could never have returned at all:
#
#     until ! pgrep -f "native-sweeps/isoimport.sh"; do sleep 30; done
#
# `pgrep -f` matches against whole command lines, and that loop's own command
# line contains the pattern — so it matches itself, and waits for the bound no
# matter what the sweep is doing. this file exists so nobody writes that again
#
# usage:
#   scripts/bg.sh start <name> <command...>   launch, return immediately
#   scripts/bg.sh wait  <name> [seconds]      wait up to N (default 540), then
#                                             report `running` and return 0 so
#                                             the caller can simply call again
#   scripts/bg.sh status <name>               how it is or how it ended, no waiting
#   scripts/bg.sh log   <name> [lines]        tail the output
#   scripts/bg.sh stop  <name>                end it, and everything it started
#
# `wait` distinguishes the two outcomes a bare sleep loop cannot: `done rc=N`
# means the job really finished and N is its exit status; `running` means it is
# still going and nothing is wrong. a command that crashes, or that a signal
# ends, still leaves its exit status, and a job whose wrapper was killed with it is
# reported as `died`, so neither is mistaken for slowness. `unknown` means the job may be running, and
# that `ps` could not say so: `stop` signals nothing then, and `wait` goes on waiting
#
# `stop` exists because there was no way to end a job, so it was done by hand
# with `pkill -f <the rung's name>`. that kills the *script* the wrapper is
# running and leaves the wrapper alive — and a wrapper running a loop simply
# advances to the next iteration and spawns the next thing. a sweep chain killed
# that way carried straight on through three more rungs and ran orphaned for 98
# minutes, while every benchmark in that session was being timed against the load
# it was making. `pkill` returning cleanly looked like success each time

set -u

# where a job's markers live: outside the project, and *per checkout*
#
# keeping them out of the project matters because `by compile` compiles every
# source it finds beside the file it was given. keeping them per checkout matters
# because `$TMPDIR` is per *user* on macos, not per session — several worktrees
# are worked in at once here, and two of them starting a job under the same
# obvious name (`relbuild`, `tests`) shared one set of markers. the second
# session's `start` deleted the first's, so the first waited on a log another
# process was writing and read a status that was never its own. that really
# happened
#
# the checkout's own path is used rather than a hash of it: it is exact, so two
# trees can never land on one directory, and each component is short enough that
# the nesting costs nothing
dir() {
  if [ -n "${BY_BG_DIR:-}" ]; then
    printf '%s\n' "$BY_BG_DIR"
    return
  fi
  local root
  root=$(git rev-parse --show-toplevel 2>/dev/null) || root=$PWD
  printf '%s\n' "${TMPDIR:-/tmp}/by-bg$root"
}

# what is at a job's pid, given the token that is next to it in its pid file: the `job`,
# `another` process, `gone` or `unknown`
#
# a pid alone does not say, because the system gives it to another process once the job
# is gone, and signalling that one can end one of the user's own apps. so each job has a
# token of its own as the `$0` of its wrapper, which `ps` shows for as long as it runs. the
# token is ascii because `ps` rewrites other characters, in some locales and not in others
#
# `unknown` is for a pid file with no token to look for, and for a `ps` that shows nothing,
# not even this shell: the job may well be running
process_of() {
  local pid="$1" token="$2"
  ps -ww -o pid= -o stat= -o command= -p "$$,$pid" 2>/dev/null |
    LC_ALL=C awk -v pid="$pid" -v token="$token" '
      $1 != pid { next }
      # a zombie has ended, and waits for its parent to notice
      $2 ~ /^Z/ { at = "gone"; next }
      { at = (token == "" ? "unknown" : index($0, token) ? "job" : "another") }
      END { print (at != "" ? at : NR && pid != "" ? "gone" : "unknown") }
    '
}

# how many processes of a job's group are left, or nothing where `ps` shows none at all
left_of() {
  ps -A -o pgid= -o stat= 2>/dev/null |
    awk -v group="$1" '$1 == group && $2 !~ /^Z/ { left++ } END { if (NR) print left + 0 }'
}

# wait for a group to end, for a number of seconds at most
wait_for_group() {
  local end=$((SECONDS + $2))
  while [ "$(left_of "$1")" != 0 ] && [ "$SECONDS" -lt "$end" ]; do
    sleep 0.5
  done
}

start() {
  local name="$1"; shift
  local d; d=$(dir); mkdir -p "$d"
  # a name still in use is the caller's mistake, not something to paper over:
  # clearing the markers under a live job orphans it, and the log it goes on
  # writing then belongs to a job nobody is waiting for
  local state; state=$(status "$name")
  case "$state" in
    running)
      printf '%s is already running — pick another name or wait for it\n' "$name" >&2
      return 1
      ;;
    unknown*)
      printf '%s may still be running (%s) — pick another name, or delete %s and %s if it is not\n' \
        "$name" "$state" "$d/$name.pid" "$d/$name.log" >&2
      return 1
      ;;
  esac
  local token; token="by-bg-$$-$(date +%s)-$RANDOM"
  rm -f "$d/$name.done" "$d/$name.log" "$d/$name.pid" "$d/$name.stopped" || return 1
  # the marker is written by the same shell that runs the command, after it
  # exits, so it cannot be missed and it carries the real status. so is the pid file,
  # before the command starts: by then this shell shows its token, so a job with a pid
  # file can be recognised, and where the file cannot be written nothing is run. the
  # command has a subshell of its own, which is all that an `exec` or `exit` in it ends.
  # and the `TERM` that `stop` sends does not end this shell before the command, so there
  # is a job to recognise for as long as the command runs
  #
  # the single quotes are the point: everything in them is for the *inner* shell to
  # expand, not for this one to expand now
  #
  # `set -m` is what makes the job stoppable: with job control on, the background
  # job leads a process group of its own whose id is its pid, so one signal to the
  # negative pid reaches the wrapper, the command, and everything the command went
  # on to spawn. without it the job shares this shell's group and there is nothing
  # to signal but the wrapper
  set -m
  # shellcheck disable=SC2016
  nohup bash -c '
    printf "%s %s\n" "$$" "$0" > "$1.new" && mv "$1.new" "$1.pid" || exit
    trap : TERM
    ("${@:2}")
    printf "%s\n" "$?" > "$1.done"
  ' "$token" "$d/$name" "$@" > "$d/$name.log" 2>&1 &
  set +m
  while [ ! -f "$d/$name.pid" ] && [ -n "$(jobs -r)" ]; do
    sleep 0.05
  done
  if [ ! -f "$d/$name.pid" ]; then
    printf '%s did not start: %s\n' "$name" "$(cat "$d/$name.log")" >&2
    rm -f "$d/$name.log"
    return 1
  fi
  printf 'started %s (log %s)\n' "$name" "$d/$name.log"
}

# end a job and everything it started
#
# a deliberate stop is recorded, because otherwise it reads as a command that a signal
# ended or, where it took `KILL`, as a job that the machine killed. and the whole point of
# `status` is that those are not the same thing
#
# the group is given a chance to exit on `TERM` before `KILL`, so a rung that
# cleans up after itself gets to. and the group is re-checked rather
# than trusted — a single kill looked like success three times in a row here while
# the loop above it had already started the next child
stop() {
  local name="$1" d; d=$(dir)
  if [ ! -f "$d/$name.log" ]; then
    printf 'missing\n'
    return 0
  fi
  if [ ! -f "$d/$name.pid" ]; then
    printf '%s is still being started — call again\n' "$name" >&2
    return 1
  fi
  # these are read once, because a `start` can put another job under the name as soon as
  # this one has ended
  local pid="" token="" how
  read -r pid token < "$d/$name.pid"
  if how=$(ended "$d" "$name" "$token"); then
    printf 'already %s\n' "$how"
    return 0
  fi
  case "$(process_of "$pid" "$token")" in
    job) ;;
    gone)
      printf 'not running\n'
      return 0
      ;;
    another)
      printf 'not running — pid %s is another process now, and was left alone\n' "$pid"
      return 0
      ;;
    *)
      printf 'cannot tell whether pid %s is %s, so it was left alone\n' "$pid" "$name" >&2
      return 1
      ;;
  esac
  # recorded first, so that nobody who asks while the job ends takes it for one that
  # finished. it counts once the job is gone
  printf '%s\n' "$token" > "$d/$name.stopped"
  # the negative pid is the process group the job leads, which `start` gave it
  kill -TERM "-$pid" 2>/dev/null
  wait_for_group "$pid" 10
  if [ "$(process_of "$pid" "$token")" = job ]; then
    kill -KILL "-$pid" 2>/dev/null
    wait_for_group "$pid" 5
  fi
  case "$(process_of "$pid" "$token")" in
    gone|another) ;;
    *)
      # a request that did not end it is not how it ends later
      [ -f "$d/$name.done" ] || rm -f "$d/$name.stopped"
      printf '%s may still be running — pid %s\n' "$name" "$pid" >&2
      return 1
      ;;
  esac
  # anything left in the group is a straggler that outlived its leader, and it is
  # the thing this verb exists to catch
  local left; left=$(left_of "$pid")
  if [ "$left" != 0 ]; then
    printf 'stopped %s, but %s process(es) remain in its group\n' "$name" "${left:-unknown}" >&2
    return 1
  fi
  printf 'stopped %s\n' "$name"
}

# whether the job with a token was asked to stop. another job of the name may have been
stopped() {
  [ -f "$1/$2.stopped" ] && [ "$(cat "$1/$2.stopped")" = "$3" ]
}

# say how the job with a token ended, where its command left an exit status
ended() {
  [ -f "$1/$2.done" ] || return 1
  if stopped "$1" "$2" "$3"; then
    printf 'stopped (by request) rc=%s\n' "$(cat "$1/$2.done")"
  else
    printf 'done rc=%s\n' "$(cat "$1/$2.done")"
  fi
}

# a job killed outright — OOM, SIGKILL, the machine giving up — never reaches the
# line that writes its marker, and without this it would report `running` until
# the caller gave up. so liveness is checked too, and by the job's pid and token, neither of
# which the shell asking the question has. that is the whole difference from `pgrep -f`,
# which can match that shell's command line and does
status() {
  local name="$1" d; d=$(dir)
  if [ ! -f "$d/$name.log" ]; then
    printf 'missing\n'
    return 0
  fi
  # a job with a log and no pid file is one that is being started
  local at=job job="" pid="" token=""
  if [ -f "$d/$name.pid" ]; then
    job=$(cat "$d/$name.pid" 2>/dev/null)
    read -r pid token <<< "$job"
    at=$(process_of "$pid" "$token")
  fi
  ended "$d" "$name" "$token" && return 0
  case "$at" in
    job) printf 'running\n' ;;
    gone|another)
      # the marker is written *before* the shell exits, so seeing the exit first
      # only means the write has not landed yet. re-read once before calling it a
      # death, or a job that merely finished quickly is reported as killed
      sleep 1
      if [ "$(cat "$d/$name.pid" 2>/dev/null)" != "$job" ]; then
        # another job was started under the name meanwhile, and took the markers away
        status "$name"
      elif ended "$d" "$name" "$token"; then
        :
      elif stopped "$d" "$name" "$token"; then
        printf 'stopped (by request)\n'
      else
        printf 'died (no exit status — killed, not finished)\n'
      fi
      ;;
    *) printf 'unknown — cannot tell whether it is still running\n' ;;
  esac
}

wait_for() {
  local name="$1" bound="${2:-540}" d; d=$(dir)
  local waited=0 state
  while state=$(status "$name"); do
    case "$state" in
      running|unknown*) ;;
      *) printf '%s\n' "$state"; return 0 ;;
    esac
    [ "$waited" -lt "$bound" ] || break
    sleep 5
    waited=$((waited + 5))
  done
  # not a failure — the caller polls again. returning 0 keeps a bounded wait
  # from reading as a broken command
  printf '%s (%ss elapsed, call again)\n' "$state" "$waited"
  return 0
}

case "${1:-}" in
  start)  shift; start "$@" ;;
  wait)   shift; wait_for "$@" ;;
  status) shift; status "$@" ;;
  log)    shift; tail -n "${2:-40}" "$(dir)/$1.log" ;;
  stop)   shift; stop "$@" ;;
  *) printf 'usage: %s {start|wait|status|log|stop} <name> [...]\n' "$0" >&2; exit 2 ;;
esac
