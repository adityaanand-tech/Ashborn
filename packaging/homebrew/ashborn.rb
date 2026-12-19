# Homebrew cask template, filled at release: the Release workflow sets `version`
# and `sha256` (the SHA-256 of Ashborn-macOS.dmg as listed in SHA256SUMS) and
# attaches the filled ashborn.rb to the release. The zero placeholder below
# never matches a real download, so an unfilled cask fails closed.
cask "ashborn" do
  version "0.0.0"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"

  url "https://github.com/adityaanand-tech/freefall/releases/download/v#{version}/Ashborn-macOS.dmg",
      verified: "github.com/adityaanand-tech/freefall/"
  name "Ashborn"
  desc "Open-source voice and screen agent that clicks and types in your apps"
  homepage "https://ashborn.run/"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on macos: ">= :sonoma"

  app "Ashborn.app"

  zap trash: [
    "~/.config/ashborn",
    "~/.ashborn",
    "~/Library/Application Support/Ashborn",
    "~/Library/Logs/Ashborn",
    "~/Library/Preferences/ai.ashborn.app.plist",
  ]

  caveats <<~EOS
    Ashborn is not notarized yet. The first time you open it, macOS blocks it:
    open System Settings > Privacy & Security and click Open Anyway.
  EOS
end
