using System.Text.RegularExpressions;
using A2AMonitor.Models;

namespace A2AMonitor.Services;

/// <summary>
/// Extracts fenced HTML/SVG/CSS/JS code blocks from agent responses and produces
/// self-contained sandboxed HTML documents for WinUI 3 WebView2 preview &amp; execution.
/// </summary>
public static partial class ArtifactExtractor
{
    [GeneratedRegex(@"```([a-zA-Z0-9_+-]*)[ \t]*\r?\n([\s\S]*?)```", RegexOptions.Compiled)]
    private static partial Regex FencedBlockRegex();

    public static IReadOnlyList<RunnableArtifact> Extract(string markdown)
    {
        if (string.IsNullOrWhiteSpace(markdown)) return [];

        var blocks = FencedBlockRegex()
            .Matches(markdown)
            .Select(m => (Lang: m.Groups[1].Value.Trim().ToLowerInvariant(), Body: m.Groups[2].Value.Trim()))
            .Where(b => !string.IsNullOrEmpty(b.Body))
            .ToList();

        if (blocks.Count == 0) return [];

        var htmlBlocks = blocks.Where(b => b.Lang is "html" or "htm" or "svg").ToList();
        var cssBlocks = blocks.Where(b => b.Lang == "css").Select(b => b.Body).ToList();
        var jsBlocks = blocks.Where(b => b.Lang is "js" or "javascript" or "mjs").ToList();

        var artifacts = new List<RunnableArtifact>();

        if (htmlBlocks.Count > 0)
        {
            var extraCss = string.Join("\n", cssBlocks);
            var extraJs = string.Join("\n", jsBlocks.Select(b => b.Body));

            for (var i = 0; i < htmlBlocks.Count; i++)
            {
                var doc = BuildHtmlDocument(
                    htmlBlocks[i].Body,
                    i == 0 ? extraCss : string.Empty,
                    i == 0 ? extraJs : string.Empty);
                var label = htmlBlocks[i].Lang == "svg" ? "Live SVG" : "Live HTML";
                var title = htmlBlocks.Count > 1 ? $"{label} {i + 1}" : label;
                artifacts.Add(new RunnableArtifact($"html-{i}-{doc.GetHashCode()}", "html", title, doc));
            }
        }
        else if (jsBlocks.Count > 0)
        {
            for (var i = 0; i < jsBlocks.Count; i++)
            {
                var doc = BuildJsRunnerDocument(jsBlocks[i].Body);
                var title = jsBlocks.Count > 1 ? $"JavaScript {i + 1}" : "Live JavaScript";
                artifacts.Add(new RunnableArtifact($"js-{i}-{doc.GetHashCode()}", "javascript", title, doc));
            }
        }

        return artifacts;
    }

    private static string BuildHtmlDocument(string source, string extraCss, string extraJs)
    {
        var styleTag = string.IsNullOrWhiteSpace(extraCss) ? "" : $"<style>{extraCss}</style>";
        var scriptTag = string.IsNullOrWhiteSpace(extraJs) ? "" : $"<script>{extraJs}</script>";

        if (source.Contains("<html", StringComparison.OrdinalIgnoreCase) ||
            source.Contains("<!doctype", StringComparison.OrdinalIgnoreCase))
        {
            return $"{styleTag}\n{source}\n{scriptTag}";
        }

        return $$"""
        <!doctype html>
        <html>
        <head>
          <meta charset="utf-8" />
          <style>
            :root { color-scheme: dark; }
            body { margin: 12px; font-family: 'Segoe UI', sans-serif; background: #0d0e14; color: #f5f5f7; }
          </style>
          {{styleTag}}
        </head>
        <body>
          {{source}}
          {{scriptTag}}
        </body>
        </html>
        """;
    }

    private static string BuildJsRunnerDocument(string script)
    {
        var safe = script.Replace("</script>", "<\\/script>", StringComparison.OrdinalIgnoreCase);
        return $$"""
        <!doctype html>
        <html>
        <head>
          <meta charset="utf-8" />
          <style>
            :root { color-scheme: dark; }
            body { margin: 12px; font-family: Consolas, monospace; font-size: 13px; background: #0d0e14; color: #e5e7eb; }
            #output { white-space: pre-wrap; word-break: break-word; }
            .line-error { color: #f87171; }
            .line-warn { color: #fbbf24; }
          </style>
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
                var orig = console[level];
                console[level] = function() {
                  var msg = Array.prototype.slice.call(arguments).map(function(a) {
                    if (typeof a === 'string') return a;
                    try { return JSON.stringify(a, null, 2); } catch (_) { return String(a); }
                  }).join(' ');
                  append(level, msg);
                  if (orig) orig.apply(console, arguments);
                };
              });
              try {
                var result = (function() { {{safe}} })();
                if (typeof result !== 'undefined') console.log(result);
              } catch (err) {
                console.error(err && err.stack ? err.stack : String(err));
              }
            })();
          </script>
        </body>
        </html>
        """;
    }
}
