cask "mixwire" do
  version "0.1.0"
  sha256 "a05ab7fc87e2c5237184f04dc8b390a799c613e3d8ebd1e4c663921cdfc333a6"

  url "https://github.com/ejb1123/MixWire/releases/download/v#{version}/MixWire-macos-universal.dmg"
  name "MixWire"
  desc "Desktop audio mixer and microphone processor"
  homepage "https://github.com/ejb1123/MixWire"

  app "MixWire.app"
end
