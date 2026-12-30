# Sourced only inside tests/pipewire.sh's isolated session.
[[ ${1:-} == --private && $HOME == "$XDG_RUNTIME_DIR" && $PIPEWIRE_RUNTIME_DIR == "$HOME" && $PWD == "$HOME" ]] || exit 2
pw-cli create-node adapter '{ factory.name=support.null-audio-sink node.name=test-mic media.class=Audio/Source/Virtual object.linger=true audio.position=[ MONO ] priority.session=1000 }'

wpctl() { timeout 4 wpctl "$@"; }
node_id() { pw-cli info "$1" | awk '/id:/{print $2}'; }
cat >mix.session.json <<'JSON'
{"unity":{"devices":["test-mic","test-output"],"desktop":["voicemeter.game","voicemeter.master"]},
 "strips":{"voicemeter.game":{"gain_db":0,"muted":false,"main":true,"stream":true}}}
JSON
sleep .4
output=$(node_id test-output)
wpctl set-volume "$output" .7
"$bin" --config mix.toml --engine &
engine=$!
sleep 1
bus=$(node_id voicemeter.game)
wpctl set-default "$bus"
sleep .6
for name in test-mic test-output voicemeter.mic-in voicemeter.master; do
    id=$(node_id "$name")
    wpctl set-volume "$id" .55
    wpctl set-mute "$id" 1
    sleep .25
    [[ $(wpctl get-volume "$id") == "Volume: 1.00 [MUTED]" ]]
    wpctl set-mute "$id" 0
done
wpctl set-volume "$bus" .5
sleep .7
grep -A2 '"voicemeter.master": {' mix.session.json | grep '"gain_db": -18.06'
# A second output should still receive the original samples at half desktop volume.
pw-record --target voicemeter.stream --rate 48000 --channels 2 --format f32 --raw - >capture &
rec=$!
sleep .3
perl -e 'print pack("f*",0.125,-0.25) x 48000' >signal
pw-play --target voicemeter.game --rate 48000 --channels 2 --format f32 --raw - <signal
kill -INT "$rec"
wait "$rec" || true
perl -e 'local $/; my @s=unpack("f*",<>); my $n=grep {abs($_-.125)<.001} @s;
    print "$n unattenuated left samples\n"; die "double attenuation" if $n<40000' capture
"$bin" --control volume-up
sleep .4
[[ $(wpctl get-volume "$bus") == "Volume: 0.52" ]]
wpctl set-default "$(node_id voicemeter.chat)"
sleep .4
pw-cli enum-params "$bus" Props | grep -A1 'channelmix.min-volume' | grep 'Float 0.000000'
"$bin" --control stop
wait "$engine"
sleep .3
[[ $(wpctl get-volume "$output") == "Volume: 0.70" ]]
echo 'Unity gain, mute, desktop fader, independent sends and restore passed'
