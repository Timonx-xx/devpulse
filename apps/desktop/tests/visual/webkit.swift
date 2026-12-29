// WKWebView 巡检引擎：标准输入每行一条 JSON 命令，标准输出每行一条 JSON 结果。由 run.mjs --engine webkit 编译并启动。
// 窗口放在屏幕外且不激活，不抢当前焦点。
import AppKit
import WebKit

setvbuf(stdout, nil, _IOLBF, 0)

final class Tab: NSObject, WKNavigationDelegate {
  let window: NSWindow
  let web: WKWebView
  var onLoad: ((String?) -> Void)?

  init(width: Double, height: Double, dark: Bool, script: String) {
    let config = WKWebViewConfiguration()
    config.websiteDataStore = .nonPersistent()
    config.userContentController.addUserScript(WKUserScript(source: script, injectionTime: .atDocumentStart, forMainFrameOnly: true))
    let frame = NSRect(x: -20000, y: -20000, width: width, height: height)
    web = WKWebView(frame: NSRect(origin: .zero, size: frame.size), configuration: config)
    window = NSWindow(contentRect: frame, styleMask: [.borderless], backing: .buffered, defer: false)
    window.isReleasedWhenClosed = false
    window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
    // 近似侧栏材质的底色：真实材质由应用窗口提供，这里只保证半透明叠色有合理背景
    let backing = dark ? NSColor(srgbRed: 0.17, green: 0.17, blue: 0.18, alpha: 1) : NSColor(srgbRed: 0.93, green: 0.93, blue: 0.94, alpha: 1)
    window.backgroundColor = backing
    web.setValue(false, forKey: "drawsBackground")
    let host = NSView(frame: web.frame)
    host.wantsLayer = true
    host.layer?.backgroundColor = backing.cgColor
    host.addSubview(web)
    window.contentView = host
    super.init()
    web.navigationDelegate = self
    window.orderFrontRegardless()
  }
  func webView(_ w: WKWebView, didFinish n: WKNavigation!) { onLoad?(nil); onLoad = nil }
  func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) { onLoad?(e.localizedDescription); onLoad = nil }
  func webView(_ w: WKWebView, didFailProvisionalNavigation n: WKNavigation!, withError e: Error) { onLoad?(e.localizedDescription); onLoad = nil }
}

var tabs: [Int: Tab] = [:]

func reply(_ id: Int, _ value: Any?, _ error: String? = nil) {
  var o: [String: Any] = ["id": id]
  if let error { o["error"] = error } else { o["value"] = value ?? NSNull() }
  let data = (try? JSONSerialization.data(withJSONObject: o)) ?? Data("{\"id\":\(id),\"error\":\"结果无法序列化\"}".utf8)
  print(String(decoding: data, as: UTF8.self))
}

@MainActor func handle(_ m: [String: Any]) {
  let id = m["id"] as! Int, key = m["tab"] as! Int
  switch m["op"] as! String {
  case "open":
    let tab = Tab(width: m["width"] as! Double, height: m["height"] as! Double, dark: m["dark"] as! Bool, script: m["script"] as! String)
    tabs[key] = tab
    tab.onLoad = { reply(id, true, $0) }
    tab.web.load(URLRequest(url: URL(string: m["url"] as! String)!))
  case "eval":
    tabs[key]!.web.callAsyncJavaScript("return await (0, eval)(src)", arguments: ["src": m["src"] as! String], in: nil, in: .page) { r in
      switch r {
      case .success(let v): reply(id, v)
      case .failure(let e): reply(id, nil, ((e as NSError).userInfo["WKJavaScriptExceptionMessage"] as? String) ?? e.localizedDescription)
      }
    }
  case "shot":
    let c = WKSnapshotConfiguration()
    c.afterScreenUpdates = true
    let tab = tabs[key]!
    tab.web.takeSnapshot(with: c) { img, err in
      guard let img else { return reply(id, nil, err?.localizedDescription ?? "截图失败") }
      let scale = m["dpr"] as! Double
      let w = Int(tab.web.bounds.width * scale), h = Int(tab.web.bounds.height * scale)
      let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
      NSGraphicsContext.saveGraphicsState()
      NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
      tab.window.backgroundColor.setFill()
      NSRect(x: 0, y: 0, width: w, height: h).fill()
      img.draw(in: NSRect(x: 0, y: 0, width: w, height: h))
      NSGraphicsContext.restoreGraphicsState()
      do {
        try rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: m["path"] as! String))
        reply(id, true)
      } catch { reply(id, nil, error.localizedDescription) }
    }
  case "close":
    tabs.removeValue(forKey: key)?.window.close()
    reply(id, true)
  default: reply(id, nil, "未知命令")
  }
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
DispatchQueue.global().async {
  while let line = readLine() {
    guard let m = (try? JSONSerialization.jsonObject(with: Data(line.utf8))) as? [String: Any] else { continue }
    DispatchQueue.main.async { MainActor.assumeIsolated { handle(m) } }
  }
  exit(0)
}
app.run()
