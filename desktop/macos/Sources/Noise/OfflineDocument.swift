import CryptoKit
import Foundation

/// A simulated main-frame HTTPS response. No scheme handler, service worker,
/// global fetch override or alternate origin. Only this copy has a new CSP.
struct OfflineDocument: Sendable {
    let html: Data
    let policy: String

    func response(for origin: ServerOrigin) -> HTTPURLResponse? {
        HTTPURLResponse(url: origin.page, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: [
            "Content-Type": "text/html; charset=utf-8", "Content-Security-Policy": policy,
            "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff"
        ])
    }
}

extension OfflineShell {
    /// Bound the expanded document too. A tiny repeated reference must not
    /// turn a valid size-limited download into an unbounded allocation.
    private static let maxDocument = 56 * 1024 * 1024

    private func replace(_ needle: String, with value: String, in text: inout String) throws {
        var count = 0, start = text.startIndex
        while let found = text.range(of: needle, options: .literal, range: start..<text.endIndex) {
            count += 1
            guard count <= 128, text.utf8.count + count * value.utf8.count <= Self.maxDocument else {
                throw OfflineError.invalid
            }
            start = found.upperBound
        }
        if count > 0 { text = text.replacingOccurrences(of: needle, with: value, options: .literal) }
    }

    private func uri(_ path: String) throws -> String {
        guard let bytes = assets[path], let mime = OfflineManifest.mime(path) else { throw OfflineError.invalid }
        return "data:\(mime);base64," + bytes.base64EncodedString()
    }

    /// Data modules have no relative base. Turn the client's static imports,
    /// re-exports and literal import()s into keys in a single import map.
    /// Keep a normal versioned URL wherever the module uses import.meta.url.
    private func module(_ path: String) throws -> String {
        var source = try text(path)
        let imports = try NSRegularExpression(pattern: #"\b(?:from\s*|import\s*(?:\(\s*)?)['"](\.\.?/[A-Za-z0-9_./-]+\.mjs)['"]"#)
        var refs = [NSTextCheckingResult]()
        imports.enumerateMatches(in: source, range: NSRange(source.startIndex..., in: source)) { match, _, stop in
            if let match { refs.append(match) }
            if refs.count > 512 { stop.pointee = true }
        }
        guard refs.count <= 512 else { throw OfflineError.invalid }
        for match in refs.reversed() {
            guard let range = Range(match.range(at: 1), in: source) else { throw OfflineError.invalid }
            let name = String(source[range])
            let target = name == "../offline.mjs" ? "/offline.mjs" : "/client/" + name.dropFirst(2)
            guard assets[target] != nil else { throw OfflineError.invalid }
            source.replaceSubrange(range, with: "@noise" + target)
        }
        for name in ["portraits.svg", "icon-192.png", "icon-512.png"] {
            let ref = "new URL('\(name)', import.meta.url)"
            if source.contains(ref) {
                try replace(ref, with: "new URL('\(try uri("/client/" + name))')", in: &source)
            }
        }
        try replace("import.meta.url", with: "new URL('\(manifest.address(path))', location.origin).href", in: &source)
        if path == "/client/voice-ns.mjs" { try voiceAssets(in: &source) }
        return "data:text/javascript;base64," + Data(source.utf8).base64EncodedString()
    }

    /// The worklet must be a URL. The two WASM variants and model are read
    /// as bytes inside this module only, without loosening connect-src.
    private func voiceAssets(in source: inout String) throws {
        let worklet = "/client/voice-ns-worklet.js"
        guard let bytes = assets[worklet] else { throw OfflineError.invalid }
        let ref = "new URL('./voice-ns-worklet.js', baseUrl).href"
        let buffer = "async function fetchBuffer(url) {"
        guard source.contains(ref), source.contains(buffer) else { throw OfflineError.invalid }
        var entries = [String]()
        for name in ["fastenhancer-tiny-simd.wasm", "fastenhancer-tiny-scalar.wasm", "fastenhancer-tiny.bin"] {
            let path = "/client/" + name
            guard let data = assets[path] else { throw OfflineError.invalid }
            entries.append("[location.origin + '\(manifest.address(path))', '\(data.base64EncodedString())']")
        }
        try replace(ref, with: "(__worklet ??= URL.createObjectURL(new Blob([__bytes('\(bytes.base64EncodedString())')], {type:'text/javascript'})))", in: &source)
        try replace(buffer, with: """
            let __worklet;
            const __bytes = s => Uint8Array.from(atob(s), c => c.charCodeAt(0));
            const __models = new Map([\(entries.joined(separator: ","))]);
            \(buffer)
              if (__models.has(url)) return __bytes(__models.get(url)).buffer;
            """, in: &source)
    }

    func document() throws -> OfflineDocument {
        try validate()
        var page = try text(OfflineManifest.page)
        let meta = #"<meta name="noise-build" content="\#(manifest.version)">"#
        guard let head = page.range(of: "<head>"), let end = page.range(of: "</head>"), head.upperBound <= end.lowerBound,
              let build = page.range(of: #"<meta name="noise-build""#),
              build.lowerBound >= head.upperBound, build.upperBound < end.lowerBound,
              page[build.lowerBound..<end.lowerBound].hasPrefix(meta),
              page[build.upperBound...].range(of: #"<meta name="noise-build""#) == nil
        else { throw OfflineError.invalid }

        var modules = [String: String](), hashes = [String](), expanded = 0
        func script(_ source: String, type: String = "") throws -> String {
            guard !source.localizedCaseInsensitiveContains("</script") else { throw OfflineError.invalid }
            let hash = Data(SHA256.hash(data: Data(source.utf8))).base64EncodedString()
            hashes.append("'sha256-\(hash)'")
            return "<script\(type)>\(source)</script>"
        }
        for path in manifest.files {
            try Task.checkCancellation()
            let url = manifest.address(path)
            switch OfflineManifest.mime(path) {
            case "text/javascript" where path.hasSuffix(".mjs"):
                let code = try module(path)
                expanded += code.utf8.count
                guard expanded <= Self.maxDocument else { throw OfflineError.invalid }
                modules["@noise" + path] = code
                let tag = #"<script type="module" src="\#(url)"></script>"#
                if page.contains(tag) {
                    let root = try script("import '@noise\(path)';", type: #" type="module""#)
                    try replace(tag, with: root, in: &page)
                }
            case "text/javascript":
                let tag = #"<script src="\#(url)" defer></script>"#
                if page.contains(tag) {
                    let code = try text(path).replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
                    try replace(tag, with: script(code), in: &page)
                }
            case "text/css":
                var css = try text(path)
                guard !css.localizedCaseInsensitiveContains("</style") else { throw OfflineError.invalid }
                if path == "/client/tokens.css" {
                    for font in manifest.files where font.hasSuffix(".woff2") {
                        try replace("url('\(font.dropFirst(8))')", with: "url('\(try uri(font))')", in: &css)
                    }
                    guard !css.contains(".woff2") else { throw OfflineError.invalid }
                }
                try replace(#"<link rel="stylesheet" href="\#(url)">"#, with: "<style>\(css)</style>", in: &page)
            case "image/png", "image/svg+xml":
                try replace("\"\(url)\"", with: "\"\(try uri(path))\"", in: &page)
            case "application/manifest+json":
                // A desktop WebView cannot install the PWA.
                try replace(#"<link rel="manifest" href="\#(url)">"#, with: "", in: &page)
            default: break
            }
        }
        guard !page.contains("src=\"/client/"), !page.contains("href=\"/client/"),
              page.contains("import '@noise/client/app.mjs';") else { throw OfflineError.invalid }
        let map = try JSONSerialization.data(withJSONObject: ["imports": modules], options: [.sortedKeys, .withoutEscapingSlashes])
        let tag = try script(String(decoding: map, as: UTF8.self), type: #" type="importmap""#)
        try replace(meta, with: meta + tag, in: &page)
        return try OfflineDocument(html: Data(page.utf8), policy: policy(hashes))
    }

    private func policy(_ hashes: [String]) throws -> String {
        guard csp.utf8.count <= 8192, csp.utf8.allSatisfy({ (32...126).contains($0) && $0 != 44 })
        else { throw OfflineError.invalid }
        var seen = Set<String>(), parts = [String]()
        for directive in csp.split(separator: ";") {
            let fields = directive.split(separator: " ").map(String.init)
            guard let name = fields.first, name == name.lowercased(), seen.insert(name).inserted else {
                throw OfflineError.invalid
            }
            var part = fields.joined(separator: " ")
            switch name {
            case "default-src": guard fields == [name, "'none'"] else { throw OfflineError.invalid }
            case "connect-src": guard fields == [name, "'self'"] else { throw OfflineError.invalid }
            case "script-src":
                guard fields.contains("'self'"), fields.dropFirst().allSatisfy({ source in
                    source == "'self'" || source == "'wasm-unsafe-eval'" ||
                        (source.hasPrefix("'sha256-") && source.hasSuffix("'") &&
                         Data(base64Encoded: String(source.dropFirst(8).dropLast()))?.count == 32)
                }) else { throw OfflineError.invalid }
                // WebKit requires trust propagation for mapped data modules.
                // No data: or unsafe-inline permission for arbitrary scripts.
                part += " 'strict-dynamic' " + hashes.joined(separator: " ")
            case "script-src-attr", "script-src-elem": throw OfflineError.invalid
            case "font-src", "img-src":
                guard fields.contains("'self'") else { throw OfflineError.invalid }
                part += " data:"
            case "style-src": guard fields.contains("'unsafe-inline'") else { throw OfflineError.invalid }
            default: break
            }
            parts.append(part)
        }
        guard seen.isSuperset(of: ["default-src", "script-src", "style-src", "connect-src", "font-src", "img-src"])
        else { throw OfflineError.invalid }
        return parts.joined(separator: "; ")
    }
}
