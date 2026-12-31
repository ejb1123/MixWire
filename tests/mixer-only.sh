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
trap 'cat report pw.log wp.log pulse.log 2>/dev/null || true; pw-link -l || true; pw-metadata -n default || true' ERR
trap 'jobs -pr | xargs -r kill 2>/dev/null || true' EXIT
mkdir -p config/pipewire/pipewire.conf.d
cp "$cd_root"/wireplumber/90-voicemeter-pipewire.conf config/pipewire/pipewire.conf.d/
pipewire >pw.log 2>&1 &
sleep .5
export XDG_DATA_HOME="$HOME/data"
mkdir -p data/wireplumber/scripts
cp "$cd_root"/wireplumber/90-voicemeter.conf config/wireplumber/wireplumber.conf.d/
cp "$cd_root"/wireplumber/voicemeter.lua data/wireplumber/scripts/
env -u PIPEWIRE_REMOTE wireplumber >wp.log 2>&1 &
pipewire-pulse >pulse.log 2>&1 &
sleep 1
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=test-mic media.class=Audio/Source/Virtual object.linger=true audio.position=[ MONO ] priority.session=1000 }'
echo "" >mix.toml
"$cd_root/target/debug/mixwire" --config mix.toml --headless --duration 30 >report 2>&1 &
mixer=$!
sleep 1
export PULSE_SERVER="unix:$HOME/pulse/native"
pw-record --target test-mic --rate 48000 --channels 1 --raw - >/dev/null &
sleep .4
pw-link -l | grep -A1 '^pw-record:input_MONO' | grep test-mic
read -r id serial < <(pw-cli ls Node | awk '/^[[:space:]]*id /{i=$2; sub(/,/,"",i)} /object.serial/{s=$3;gsub(/"/,"",s)} /node.name = "voicemeter.mic"/{print i,s;exit}')
mode() {
    pw-metadata -n default "$id" voicemeter.mixer-only "$1" Spa:String
    sleep .6
}
check_visible() {
    pw-cli ls Node | grep 'node.name = "test-mic"'
    pactl list short sources | grep test-mic
    pw-metadata -n default | grep "voicemeter.policy.*value:'off'"
}
check_hidden() {
    PIPEWIRE_REMOTE=pipewire-0-manager pw-cli ls Node >all-nodes
    grep -q 'node.name = "test-mic"' all-nodes
    pw-metadata -n default | grep "voicemeter.policy.*value:'$id'"
    pw-cli ls Node >nodes
    pactl list short sources >sources
    grep 'voicemeter.mic"' nodes
    grep voicemeter.mic sources
    if grep -E 'test-mic|hot-mic' nodes sources; then exit 1; fi
    PIPEWIRE_REMOTE=pipewire-0-manager pw-link -l >links
    grep -A1 '^voicemeter.mic-in:input_MONO' links | grep test-mic
    grep -A1 '^pw-record:input_MONO' links | grep 'voicemeter.mic:capture'
}
mode "$serial"
check_hidden
mode off
check_visible
mode "$serial"
pw-record -P '{node.name=late}' --target test-mic --rate 48000 --channels 1 --raw - >/dev/null &
pw-record -P '{node.name=other-mix}' --target voicemeter.stream --rate 48000 --channels 2 --raw - >/dev/null &
parecord --raw >/dev/null &
# Create simulated hardware from the manager connection so the creator retains access while ordinary clients are restricted.
PIPEWIRE_REMOTE=pipewire-0-manager pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=hot-mic media.class=Audio/Source/Virtual object.linger=true audio.position=[ MONO ] priority.session=5 }'
sleep .6
check_hidden
grep -q 'node.name = "hot-mic"' all-nodes
grep -A1 '^late:input_MONO' links | grep 'voicemeter.mic:capture'
grep -A1 '^other-mix:input_FL' links | grep voicemeter.stream
grep -A1 '^parecord:input_MONO' links | grep 'voicemeter.mic:capture'
kill -KILL "$mixer"
wait "$mixer" 2>/dev/null || true
sleep .8
check_visible
echo "Mixer-only mode passed"
