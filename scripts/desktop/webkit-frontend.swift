// Standalone, mock-only WKWebView smoke test. No Tauri IPC, remote endpoint,
// credentials or library access. Run from the repo root after pnpm build:mock.
import AppKit
import WebKit

struct Configuration: Decodable {
    struct App: Decodable {
        struct Security: Decodable { let csp: String }
        let security: Security
    }
    let app: App
}

final class Assets: NSObject, WKURLSchemeHandler, WKNavigationDelegate {
    let directory: URL
    let policy: String

    init(_ directory: URL, _ policy: String) {
        self.directory = directory.resolvingSymlinksInPath()
        self.policy = policy
    }

    func webView(_ view: WKWebView, start task: WKURLSchemeTask) {
        guard let url = task.request.url, url.host == "localhost" else {
            task.didFailWithError(URLError(.badURL))
            return
        }
        let path = url.path == "/" ? "index.html" : url.path
        let file = directory.appendingPathComponent(path).resolvingSymlinksInPath()
        let types = ["html": "text/html", "js": "text/javascript", "css": "text/css",
                     "svg": "image/svg+xml", "json": "application/json", "png": "image/png"]
        guard file.path.hasPrefix(directory.path + "/"), let type = types[file.pathExtension],
              let data = try? Data(contentsOf: file),
              let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: [
                "Content-Type": type + (type.hasPrefix("text/") ? "; charset=utf-8" : ""),
                "Content-Security-Policy": policy,
                "Access-Control-Allow-Origin": "tauri://localhost"
              ]) else {
            print("Asset unavailable", path)
            task.didFailWithError(URLError(.fileDoesNotExist))
            return
        }
        task.didReceive(response)
        task.didReceive(data)
        task.didFinish()
    }
    func webView(_ view: WKWebView, stop task: WKURLSchemeTask) {}

    func webView(_ view: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        decisionHandler(action.request.url?.scheme == "tauri" ? .allow : .cancel)
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let directory = URL(fileURLWithPath: CommandLine.arguments.dropFirst().first ?? "dist-mock", isDirectory: true)
let config = try JSONDecoder().decode(Configuration.self, from: Data(contentsOf: URL(fileURLWithPath: "src-tauri/tauri.conf.json")))
let assets = Assets(directory, config.app.security.csp)
let windows = [("", "[role=gridcell][data-col=title]"), ("#preferences/analysis", "[role=tab]"),
               ("#sync", "[data-windowed]"), ("#report", "textarea"), ("#log", "[role=log]")]
print(ProcessInfo.processInfo.operatingSystemVersionString,
      Bundle(for: WKWebView.self).object(forInfoDictionaryKey: "CFBundleVersion") ?? "unknown")
var current: WKWebView?
var failures = 0
func openWindow(_ index: Int) {
    if index == windows.count { exit(failures == 0 ? 0 : 1) }
    let configuration = WKWebViewConfiguration()
    configuration.websiteDataStore = .nonPersistent()
    configuration.setURLSchemeHandler(assets, forURLScheme: "tauri")
    let view = WKWebView(frame: NSRect(x: 0, y: 0, width: 1600, height: 980), configuration: configuration)
    current = view
    view.navigationDelegate = assets
    let (route, selector) = windows[index]
    guard let url = URL(string: "tauri://localhost/index.html" + route) else { exit(2) }
    view.load(URLRequest(url: url))
    let deadline = Date().addingTimeInterval(25)
    func inspect() {
        let script = """
        (function () {
          var el = document.querySelector('\(selector)');
          if (el && el.offsetHeight && el.offsetWidth && document.styleSheets.length)
            return 'ready ' + el.offsetWidth + 'x' + el.offsetHeight;
          return document.body ? document.body.innerText.slice(0, 100) : 'loading';
        })()
        """
        view.evaluateJavaScript(script) { result, error in
            let state = result as? String ?? error?.localizedDescription ?? "no result"
            if state.hasPrefix("ready ") || Date() >= deadline {
                print(url.absoluteString, state)
                if !state.hasPrefix("ready ") { failures += 1 }
                openWindow(index + 1)
            } else {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { inspect() }
            }
        }
    }
    inspect()
}
openWindow(0)
app.run()
