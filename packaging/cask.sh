#!/usr/bin/env bash
set -euo pipefail
cd target/dist
sha=$(shasum -a 256 MixWire-macos-universal.dmg | cut -d' ' -f1)
cat >mixwire.rb <<RUBY
cask "mixwire" do
  version "${TAG#v}"
  sha256 "$sha"

  url "https://github.com/ejb1123/MixWire/releases/download/v#{version}/MixWire-macos-universal.dmg"
  name "MixWire"
  desc "Desktop audio mixer and microphone processor"
  homepage "https://github.com/ejb1123/MixWire"

  app "MixWire.app"
end
RUBY
