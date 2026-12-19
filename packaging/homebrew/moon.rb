cask "moon" do
  arch arm: "aarch64"

  version "0.2.0"
  # SHA-256 of Moon-aarch64.dmg from the v0.2.0 GitHub Release.
  sha256 "2ae970a213d4573b98c0b0ff9ae8fc96eef8aba706a802bfebb92f2dddafaec7"

  url "https://github.com/handonn2000/moon/releases/download/v#{version}/Moon-#{arch}.dmg"
  name "Moon"
  desc "Agent-native code editor"
  homepage "https://github.com/handonn2000/moon"

  depends_on arch: :arm64
  depends_on :macos

  # Moon updates itself from GitHub Releases; `brew upgrade` skips it unless --greedy.
  auto_updates true

  app "Moon.app"
  binary "#{appdir}/Moon.app/Contents/MacOS/cli", target: "moon"

  postflight_steps do
    run "/usr/bin/xattr",
        args:         ["-dr", "com.apple.quarantine", "{{appdir}}/Moon.app"],
        must_succeed: false
  end

  zap trash: [
    "~/.config/moon",
    "~/.local/state/Moon",
    "~/Library/Application Support/Moon",
    "~/Library/Caches/io.github.handonn2000.Moon",
    "~/Library/Caches/Moon",
    "~/Library/HTTPStorages/io.github.handonn2000.Moon",
    "~/Library/Logs/Moon",
    "~/Library/Preferences/io.github.handonn2000.Moon.plist",
    "~/Library/Saved Application State/io.github.handonn2000.Moon.savedState",
  ]
end
