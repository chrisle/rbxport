cask "rbxport" do
  arch arm: "aarch64", intel: "x86_64"

  version "1.11.0"
  sha256 arm:   "7bc4b9b974b5608c301054f638d5a2bbcab86b678373011a6e43af51d84fb873",
         intel: "ceecdd4373279184bf991b51357eec8f30d66afeb049456f5a98ee53a3118ca4"

  url "https://download.rbxport.com/rbxport-#{version}-darwin-#{arch}.dmg"
  name "RBXport"
  desc "DJ library and USB export manager"
  homepage "https://rbxport.com/"

  livecheck do
    url "https://download.rbxport.com/latest.json"
    strategy :json do |json|
      json["version"]
    end
  end

  # RBXport updates itself; `brew upgrade --greedy` still tracks new releases.
  auto_updates true
  depends_on macos: ">= :big_sur"

  app "rbxport.app"

  uninstall quit: "com.rbxport.app"

  # Only caches, preferences, saved window state and logs. The RBXport data
  # folder's backups and grid edits, and every rekordbox library, are user
  # data and are never listed here.
  zap trash: [
    "~/Library/Application Support/rbxport/logs",
    "~/Library/Caches/com.rbxport.app",
    "~/Library/HTTPStorages/com.rbxport.app",
    "~/Library/Preferences/com.rbxport.app.plist",
    "~/Library/Saved Application State/com.rbxport.app.savedState",
    "~/Library/WebKit/com.rbxport.app",
  ]
end
