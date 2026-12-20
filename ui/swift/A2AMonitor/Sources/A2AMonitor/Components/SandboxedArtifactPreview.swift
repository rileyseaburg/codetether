import Foundation
import SwiftUI
#if os(iOS)
import UIKit
import WebKit
#endif

/// A runnable HTML page, SVG, or JavaScript snippet extracted from an agent response.
struct RunnableArtifact: Identifiable, Equatable {
    enum Kind: String, Equatable {
        case html
        case javascript
    }

    let id: String
    let kind: Kind
    let title: String
    let htmlDocument: String
}

/// Extracts fenced HTML/SVG/JS code blocks from agent markdown and builds
/// self-contained documents for ephemeral, sandboxed WKWebView execution.
enum ArtifactExtractor {
    private struct CodeBlock {
        let lang: String
        let body: String
    }

    static func extract(from markdown: String) -> [RunnableArtifact] {
        let blocks = parseFencedBlocks(markdown)
        guard !blocks.isEmpty else { return [] }

        let htmlBlocks = blocks.filter { ["html", "htm", "svg"].contains($0.lang) }
        let cssBlocks = blocks.filter { $0.lang == "css" }
        let jsBlocks = blocks.filter { ["js", "javascript", "mjs"].contains($0.lang) }

        var artifacts: [RunnableArtifact] = []

        if !htmlBlocks.isEmpty {
            let companionCSS = cssBlocks.map(\.body).joined(separator: "\n")
            let companionJS = jsBlocks.map(\.body).joined(separator: "\n")
            for (index, block) in htmlBlocks.enumerated() {
                let isPrimary = index == 0
                let doc = buildHTMLDocument(
                    source: block.body,
                    extraCSS: isPrimary ? companionCSS : "",
                    extraJS: isPrimary ? companionJS : ""
                )
                let label = block.lang == "svg" ? "Live SVG" : "Live HTML"
                let title = htmlBlocks.count > 1 ? "\(label) \(index + 1)" : label
                artifacts.append(RunnableArtifact(
                    id: "html-\(index)-\(doc.hashValue)",
                    kind: .html,
                    title: title,
                    htmlDocument: doc
                ))
            }
        } else if !jsBlocks.isEmpty {
            for (index, block) in jsBlocks.enumerated() {
                let doc = buildJavaScriptRunnerDocument(script: block.body)
                let title = jsBlocks.count > 1 ? "JavaScript \(index + 1)" : "Live JavaScript"
                artifacts.append(RunnableArtifact(
                    id: "js-\(index)-\(doc.hashValue)",
                    kind: .javascript,
                    title: title,
                    htmlDocument: doc
                ))
            }
        }

        return artifacts
    }

    private static func parseFencedBlocks(_ text: String) -> [CodeBlock] {
        let pattern = #"```([a-zA-Z0-9_+-]*)[ \t]*\r?\n([\s\S]*?)```"#
        guard let regex = try? NSRegularExpression(pattern: pattern) else { return [] }
        let ns = text as NSString
        let matches = regex.matches(in: text, range: NSRange(location: 0, length: ns.length))
        return matches.compactMap { match in
            let lang = ns.substring(with: match.range(at: 1)).trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let body = ns.substring(with: match.range(at: 2)).trimmingCharacters(in: .newlines)
            guard !body.isEmpty else { return nil }
            return CodeBlock(lang: lang, body: body)
        }
    }

    private static let bridgeScript = """
    <script>
    (function() {
      function post(payload) {
        try {
          if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.a2aSandbox) {
            window.webkit.messageHandlers.a2aSandbox.postMessage(payload);
          }
        } catch (_) {}
      }
      function fmt(args) {
        return Array.prototype.slice.call(args).map(function(a) {
          if (typeof a === 'string') return a;
          try { return JSON.stringify(a); } catch (_) { return String(a); }
        }).join(' ');
      }
      ['log', 'info', 'warn', 'error'].forEach(function(level) {
        var orig = console[level];
        console[level] = function() {
          post({ type: 'console', level: level, text: fmt(arguments) });
          if (orig) try { orig.apply(console, arguments); } catch (_) {}
        };
      });
      window.addEventListener('error', function(e) {
        post({ type: 'console', level: 'error', text: (e.message || 'Script error') });
      });
      function reportHeight() {
        var h = Math.max(
          document.body ? document.body.scrollHeight : 0,
          document.documentElement ? document.documentElement.scrollHeight : 0
        );
        if (h > 0) post({ type: 'height', value: h });
      }
      window.addEventListener('load', function() {
        reportHeight();
        setTimeout(reportHeight, 250);
      });
      if (typeof ResizeObserver !== 'undefined') {
        try {
          new ResizeObserver(reportHeight).observe(document.documentElement);
        } catch (_) {}
      }
    })();
    </script>
    """

    private static func buildHTMLDocument(source: String, extraCSS: String, extraJS: String) -> String {
        let lower = source.lowercased()
        let styleBlock = extraCSS.isEmpty ? "" : "<style>\(extraCSS)</style>"
        let scriptBlock = extraJS.isEmpty ? "" : "<script>\(extraJS)</script>"

        if lower.contains("<html") || lower.contains("<!doctype") {
            var doc = source
            if let headEnd = doc.range(of: "</head>", options: .caseInsensitive) {
                doc.insert(contentsOf: "\n\(bridgeScript)\n\(styleBlock)\n", at: headEnd.lowerBound)
            } else {
                doc = bridgeScript + "\n" + styleBlock + "\n" + doc
            }
            if !scriptBlock.isEmpty {
                if let bodyEnd = doc.range(of: "</body>", options: .caseInsensitive) {
                    doc.insert(contentsOf: "\n\(scriptBlock)\n", at: bodyEnd.lowerBound)
                } else {
                    doc += "\n" + scriptBlock
                }
            }
            return doc
        }

        return """
        <!doctype html>
        <html>
        <head>
          <meta charset="utf-8" />
          <meta name="viewport" content="width=device-width, initial-scale=1.0" />
          <style>
            :root { color-scheme: dark; }
            body {
              margin: 12px;
              font-family: -apple-system, BlinkMacSystemFont, sans-serif;
              background: #0d0e14;
              color: #f5f5f7;
            }
          </style>
          \(bridgeScript)
          \(styleBlock)
        </head>
        <body>
          \(source)
          \(scriptBlock)
        </body>
        </html>
        """
    }

    private static func buildJavaScriptRunnerDocument(script: String) -> String {
        let safeScript = script.replacingOccurrences(of: "</script>", with: "<\\/script>")
        return """
        <!doctype html>
        <html>
        <head>
          <meta charset="utf-8" />
          <meta name="viewport" content="width=device-width, initial-scale=1.0" />
          <style>
            :root { color-scheme: dark; }
            body {
              margin: 12px;
              font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
              font-size: 13px;
              background: #0d0e14;
              color: #e5e7eb;
            }
            #output { white-space: pre-wrap; word-break: break-word; }
            .line-error { color: #f87171; }
            .line-warn { color: #fbbf24; }
          </style>
          \(bridgeScript)
        </head>
        <body>
          <div id="app"></div>
          <div id="output"></div>
          <script>
            (function() {
              var out = document.getElementById('output');
              function append(level, text) {
                var div = document.createElement('div');
                div.className = 'line-' + level;
                div.textContent = text;
                out.appendChild(div);
              }
              ['log', 'info', 'warn', 'error'].forEach(function(level) {
                var prev = console[level];
                console[level] = function() {
                  var msg = Array.prototype.slice.call(arguments).map(function(a) {
                    if (typeof a === 'string') return a;
                    try { return JSON.stringify(a, null, 2); } catch (_) { return String(a); }
                  }).join(' ');
                  append(level, msg);
                  if (prev) prev.apply(console, arguments);
                };
              });
              try {
                var __result = (function() {
                  \(safeScript)
                })();
                if (typeof __result !== 'undefined') {
                  console.log(__result);
                }
              } catch (err) {
                console.error(err && err.stack ? err.stack : String(err));
              }
            })();
          </script>
        </body>
        </html>
        """
    }
}

#if os(iOS)
struct SandboxConsoleEntry: Identifiable, Equatable {
    let id = UUID()
    let level: String
    let text: String
}

/// Ephemeral, sandboxed WKWebView that renders agent-generated HTML and runs JavaScript
/// without access to app Keychain, cookies, or the A2A API origin.
struct SandboxedWebView: UIViewRepresentable {
    let htmlDocument: String
    let reloadToken: Int
    @Binding var contentHeight: CGFloat
    @Binding var consoleEntries: [SandboxConsoleEntry]

    func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.allowsInlineMediaPlayback = true

        let prefs = WKWebpagePreferences()
        prefs.allowsContentJavaScript = true
        config.defaultWebpagePreferences = prefs

        let controller = WKUserContentController()
        controller.add(WeakScriptHandler(target: context.coordinator), name: "a2aSandbox")
        config.userContentController = controller

        let webView = WKWebView(frame: .zero, configuration: config)
        webView.navigationDelegate = context.coordinator
        webView.isOpaque = false
        webView.backgroundColor = .clear
        webView.scrollView.backgroundColor = .clear
        context.coordinator.lastHTML = htmlDocument
        context.coordinator.lastReloadToken = reloadToken
        webView.loadHTMLString(htmlDocument, baseURL: nil)
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        context.coordinator.parent = self
        if context.coordinator.lastHTML != htmlDocument || context.coordinator.lastReloadToken != reloadToken {
            context.coordinator.lastHTML = htmlDocument
            context.coordinator.lastReloadToken = reloadToken
            DispatchQueue.main.async {
                consoleEntries = []
            }
            webView.loadHTMLString(htmlDocument, baseURL: nil)
        }
    }

    static func dismantleUIView(_ webView: WKWebView, coordinator: Coordinator) {
        webView.configuration.userContentController.removeScriptMessageHandler(forName: "a2aSandbox")
        webView.navigationDelegate = nil
    }

    final class Coordinator: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
        var parent: SandboxedWebView
        var lastHTML = ""
        var lastReloadToken = 0

        init(parent: SandboxedWebView) {
            self.parent = parent
        }

        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            guard let body = message.body as? [String: Any],
                  let type = body["type"] as? String else { return }
            DispatchQueue.main.async {
                if type == "height", let value = body["value"] as? Double, value > 0 {
                    let clamped = min(max(CGFloat(value) + 16, 140), 460)
                    if abs(self.parent.contentHeight - clamped) > 4 {
                        self.parent.contentHeight = clamped
                    }
                } else if type == "console", let text = body["text"] as? String {
                    let level = body["level"] as? String ?? "log"
                    if self.parent.consoleEntries.count < 100 {
                        self.parent.consoleEntries.append(SandboxConsoleEntry(level: level, text: text))
                    }
                }
            }
        }

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            guard let url = navigationAction.request.url else {
                decisionHandler(.allow)
                return
            }
            let scheme = url.scheme?.lowercased() ?? ""
            if scheme == "about" || scheme == "data" || scheme == "blob" {
                decisionHandler(.allow)
            } else if navigationAction.navigationType == .linkActivated,
                      ["https", "http"].contains(scheme) {
                UIApplication.shared.open(url)
                decisionHandler(.cancel)
            } else {
                decisionHandler(.cancel)
            }
        }
    }

    private final class WeakScriptHandler: NSObject, WKScriptMessageHandler {
        weak var target: WKScriptMessageHandler?
        init(target: WKScriptMessageHandler) { self.target = target }
        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            target?.userContentController(userContentController, didReceive: message)
        }
    }
}

/// Interactive inline preview card for model-generated HTML/SVG/JS artifacts.
struct LiveArtifactCard: View {
    let artifact: RunnableArtifact
    @State private var reloadToken = 0
    @State private var contentHeight: CGFloat = 220
    @State private var consoleEntries: [SandboxConsoleEntry] = []
    @State private var showingFullScreen = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: artifact.kind == .html ? "globe" : "chevron.left.forwardslash.chevron.right")
                    .foregroundStyle(.cyan)
                    .accessibilityHidden(true)
                Text(artifact.title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(.white)
                Spacer()
                Button {
                    reloadToken += 1
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.subheadline)
                        .frame(minWidth: 44, minHeight: 44)
                }
                .accessibilityLabel("Reload \(artifact.title)")

                Button {
                    showingFullScreen = true
                } label: {
                    Image(systemName: "arrow.up.left.and.arrow.down.right")
                        .font(.subheadline)
                        .frame(minWidth: 44, minHeight: 44)
                }
                .accessibilityLabel("Expand \(artifact.title) full screen")
            }
            .padding(.horizontal, 12)
            .background(Color.white.opacity(0.06))

            SandboxedWebView(
                htmlDocument: artifact.htmlDocument,
                reloadToken: reloadToken,
                contentHeight: $contentHeight,
                consoleEntries: $consoleEntries
            )
            .frame(height: contentHeight)

            if !consoleEntries.isEmpty {
                Divider().background(Color.white.opacity(0.15))
                VStack(alignment: .leading, spacing: 4) {
                    Text("Console")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(.white.opacity(0.75))
                    ForEach(consoleEntries.prefix(12)) { entry in
                        Text("[\(entry.level)] \(entry.text)")
                            .font(.caption.monospaced())
                            .foregroundStyle(entry.level == "error" ? .red : (entry.level == "warn" ? .yellow : .white.opacity(0.9)))
                            .textSelection(.enabled)
                    }
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.black.opacity(0.45))
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .stroke(Color.white.opacity(0.18), lineWidth: 1)
        )
        .sheet(isPresented: $showingFullScreen) {
            NavigationStack {
                SandboxedWebView(
                    htmlDocument: artifact.htmlDocument,
                    reloadToken: reloadToken,
                    contentHeight: .constant(600),
                    consoleEntries: $consoleEntries
                )
                .ignoresSafeArea(edges: .bottom)
                .navigationTitle(artifact.title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .confirmationAction) {
                        Button("Done") { showingFullScreen = false }
                    }
                }
            }
        }
    }
}
#endif
