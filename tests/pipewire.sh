#!/usr/bin/env bash
# Isolated smoke test. Never connect to the desktop daemon or enumerate hardware.
set -euo pipefail
if [[ ${1:-} != --private ]]; then
    runtime=$(mktemp -d)
    trap 'rm -rf -- "$runtime"' EXIT
    HOME="$runtime" XDG_RUNTIME_DIR="$runtime" PIPEWIRE_RUNTIME_DIR="$runtime" \
    XDG_CONFIG_HOME="$runtime/config" XDG_STATE_HOME="$runtime/state" \
    PIPEWIRE_REMOTE=pipewire-0 dbus-run-session -- bash "$0" --private
    exit
fi
[[ "$HOME" == "$XDG_RUNTIME_DIR" && "$PIPEWIRE_RUNTIME_DIR" == "$HOME" && ! -e "$HOME/pipewire-0" ]] || exit 2
cd_root=$PWD
cd "$XDG_RUNTIME_DIR"
mkdir -p config/wireplumber/wireplumber.conf.d
cat > config/wireplumber/wireplumber.conf.d/99-no-hardware.conf <<'CONF'
wireplumber.profiles = {
  main = {
    monitor.alsa = disabled
    monitor.bluez = disabled
    monitor.bluez-midi = disabled
    monitor.v4l2 = disabled
    monitor.libcamera = disabled
  }
}
CONF
trap 'cat pw.log wp.log 2>/dev/null || true; pw-link -l || true; pw-metadata -n default || true' ERR
trap 'jobs -pr | xargs -r kill 2>/dev/null || true' EXIT
pipewire >pw.log 2>&1 &
sleep .5
wireplumber >wp.log 2>&1 &
sleep 1
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=test-output media.class=Audio/Sink object.linger=true audio.position=[ FL FR ] priority.session=1000 }'
echo '[output]
target="test-output"' > mix.toml
cat > mix.session.json <<'JSON'
{"routes":{"Stream/Output/Audio|TestPlayer":"voicemeter.game"},
 "strips":{"voicemeter.game":{"gain_db":0,"muted":false,"main":false,"stream":true}}}
JSON
bin="$cd_root/target/debug/mixwire"
if [[ ${MIXWIRE_UNITY_TEST:-0} == 1 ]]; then
    source "$cd_root/tests/unity.sh"
    exit
fi
if [[ ${MIXWIRE_BACKGROUND_TEST:-0} == 1 ]]; then
    unset WAYLAND_DISPLAY
    Xvfb -noreset -displayfd 3 -screen 0 1280x760x24 -nolisten tcp 3>display &
    for _ in {1..50}; do [[ -s display ]] && break; sleep .1; done
    export DISPLAY=":$(cat display)"
    "$bin" --config mix.toml --engine >report &
else
    "$bin" --config mix.toml --headless --duration 5 >report &
fi
mixer=$!
# A cold launch can take longer than one second on a busy builder.
for _ in {1..60}; do
    if pw-link -o | grep -q '^voicemeter.stream:'; then break; fi
    kill -0 "$mixer"
    sleep .05
done
sleep .2
if pw-link -l | grep -q voicemeter.mic-in; then
    echo "Mic input connected without an external source" >&2
    pw-link -l
    exit 1
fi
pw-link -o | grep voicemeter.stream
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=test-mic media.class=Audio/Source/Virtual object.linger=true audio.position=[ MONO ] priority.session=1000 }'
sleep .5
pw-link -l | grep -A2 "test-mic:capture_MONO" | grep voicemeter.mic-in
pw-record --target voicemeter.stream --rate 48000 --channels 2 --format f32 --raw - >capture &
rec=$!
sleep .3
perl -e 'print pack("f*",0.125,-0.25) x 48000' >signal
if [[ ${MIXWIRE_BACKGROUND_TEST:-0} == 1 ]]; then
    status=$("$bin" --control status)
    node=$(pw-cli info voicemeter.game | grep 'object.serial')
    "$bin" --config mix.toml >window.log 2>&1 &
    window=$!
    sleep 1
fi
for i in 1 2; do
    pw-play -P '{ application.name = TestPlayer node.name = TestPlayer }' --rate 48000 --channels 2 --format f32 --raw - <signal &
    player=$!
    sleep .5
    pw-link -l | grep -A2 'TestPlayer:output_FL' | grep voicemeter.game
    if [[ ${MIXWIRE_BACKGROUND_TEST:-0} == 1 ]]; then
        kill "$window"
        wait "$window" || true
        [[ $("$bin" --control status) == "$status" ]]
        [[ $(pw-cli info voicemeter.game | grep 'object.serial') == "$node" ]]
        if [[ $i == 1 ]]; then
            "$bin" --config mix.toml >>window.log 2>&1 &
            window=$!
        fi
    fi
    wait "$player"
done
kill -INT "$rec"
wait "$rec" || true
perl -e 'local $/; my @s=unpack("f*",<>); my $n=0;
    for(my $i=0; $i+1<@s; $i+=2) {
        $n++ if abs($s[$i]-.125)<.001 && abs($s[$i+1]+.25)<.001;
    }
    print "$n matching stereo frames\n"; die "missing audio" if $n<60000' capture
if [[ ${MIXWIRE_BACKGROUND_TEST:-0} == 1 ]]; then
    "$bin" --control mute
    "$bin" --control volume-down
    sleep .6
    grep '"mic_mute": true' mix.session.json
    "$bin" --control stop
fi
wait "$mixer"
cat report
if grep -q "^error:" report; then exit 1; fi
