# Template. packaging/desktop/manifests/render.sh writes the rendered cask; copy that to the tap's Casks/.
cask "cashpilot-desktop" do
  arch arm: "arm64", intel: "amd64"

  version "@VERSION@"
  sha256 arm:   "@SHA_DARWIN_ARM64@",
         intel: "@SHA_DARWIN_AMD64@"

  url "https://github.com/GeiserX/CashPilot/releases/download/v#{version}/CashPilot-Desktop-darwin-#{arch}.zip"
  name "CashPilotClub Desktop"
  desc "Deploy and track bandwidth sharing, DePIN, mining, GPU and storage earners"
  homepage "https://github.com/GeiserX/CashPilot"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on macos: :monterey

  app "cashpilot-desktop.app"

  zap launchctl: "cloud.cashpilot.desktop.helper",
      trash:     [
        "~/.tart/cache/IPSWs/UniversalMac_26.6.2_25G83_Restore.ipsw",
        "~/.tart/cache/IPSWs/UniversalMac_26.6.2_25G83_Restore.ipsw.part",
        "~/.tart/vms/CashPilot-VM",
        "~/Library/Application Support/com.cashpilot.desktop",
        "~/Library/Application Support/com.wails.cashpilot-desktop",
        "~/Library/Caches/CashPilot",
        "~/Library/Caches/com.wails.cashpilot-desktop",
        "~/Library/HTTPStorages/com.wails.cashpilot-desktop",
        "~/Library/LaunchAgents/cloud.cashpilot.desktop.helper.plist",
        "~/Library/Preferences/com.wails.cashpilot-desktop.plist",
        "~/Library/Saved Application State/com.wails.cashpilot-desktop.savedState",
        "~/Library/WebKit/com.wails.cashpilot-desktop",
      ]

  # The helper is in zap only: brew runs a cask's uninstall step on every upgrade,
  # which would unload the helper and delete its LaunchAgent each time.
  caveats <<~EOS
    If you turned on the background helper, turn it off in Settings before you
    uninstall, or uninstall with --zap.

    If you set up the Secure VM from the app's Security page, remove it there
    before you uninstall. Its system files in /Library stay until you do.
  EOS
end
