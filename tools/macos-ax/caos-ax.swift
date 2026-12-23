import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

// MARK: - JSON, Flag & Geometry Helpers

private func emitJSON(_ value: Any, exitCode: Int32 = 0) -> Never {
    if let data = try? JSONSerialization.data(withJSONObject: value, options: [.sortedKeys]),
       let text = String(data: data, encoding: .utf8) {
        print(text)
    } else {
        print("{\"ok\":false,\"error\":\"json_serialization_failed\"}")
    }
    fflush(stdout)
    Foundation.exit(exitCode)
}

private func failJSON(_ message: String, code: Int32 = 1, extra: [String: Any] = [:]) -> Never {
    var payload: [String: Any] = ["ok": false, "error": message]
    for (k, v) in extra { payload[k] = v }
    emitJSON(payload, exitCode: code)
}

private func roundCoord(_ v: CGFloat) -> Double {
    (Double(v) * 10.0).rounded() / 10.0
}

private func rectJSON(_ origin: CGPoint, _ size: CGSize) -> [String: Any] {
    [
        "x": roundCoord(origin.x),
        "y": roundCoord(origin.y),
        "width": roundCoord(size.width),
        "height": roundCoord(size.height),
    ]
}

private struct FlagReader {
    let args: [String]
    let command: String
    var index = 0

    mutating func nextFlag() -> String? {
        guard index < args.count else { return nil }
        let token = args[index]
        index += 1
        return token
    }

    mutating func stringValue(_ flag: String) -> String {
        guard index < args.count else { failJSON("\(flag) requires a value") }
        let val = args[index]
        index += 1
        return val
    }

    mutating func intValue(_ flag: String, where predicate: (Int) -> Bool, message: String) -> Int {
        guard index < args.count, let v = Int(args[index]), predicate(v) else {
            failJSON(message)
        }
        index += 1
        return v
    }

    mutating func doubleValue(_ flag: String, where predicate: (Double) -> Bool = { $0.isFinite }, message: String) -> Double {
        guard index < args.count, let v = Double(args[index]), predicate(v) else {
            failJSON(message)
        }
        index += 1
        return v
    }

    func unknown(_ arg: String) -> Never {
        failJSON("unknown argument for \(command): \(arg)")
    }
}

// MARK: - AX Attribute Helpers (Quartz top-left coordinate system)

private func axCopyValue(_ element: AXUIElement, _ attr: String) -> CFTypeRef? {
    var value: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, attr as CFString, &value) == .success ? value : nil
}

private func axString(_ element: AXUIElement, _ attr: String) -> String? {
    axCopyValue(element, attr) as? String
}

private func axChildren(_ element: AXUIElement, _ attr: String = kAXChildrenAttribute as String) -> [AXUIElement] {
    (axCopyValue(element, attr) as? [AXUIElement]) ?? []
}

private func axPoint(_ element: AXUIElement, _ attr: String = kAXPositionAttribute as String) -> CGPoint? {
    guard let raw = axCopyValue(element, attr), CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
    var pt = CGPoint.zero
    return AXValueGetValue(raw as! AXValue, .cgPoint, &pt) ? pt : nil
}

private func axSize(_ element: AXUIElement, _ attr: String = kAXSizeAttribute as String) -> CGSize? {
    guard let raw = axCopyValue(element, attr), CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
    var sz = CGSize.zero
    return AXValueGetValue(raw as! AXValue, .cgSize, &sz) ? sz : nil
}

@discardableResult
private func axSetPoint(_ element: AXUIElement, _ pt: CGPoint) -> AXError {
    var mutable = pt
    guard let val = AXValueCreate(.cgPoint, &mutable) else { return .failure }
    return AXUIElementSetAttributeValue(element, kAXPositionAttribute as CFString, val)
}

@discardableResult
private func axSetSize(_ element: AXUIElement, _ sz: CGSize) -> AXError {
    var mutable = sz
    guard let val = AXValueCreate(.cgSize, &mutable) else { return .failure }
    return AXUIElementSetAttributeValue(element, kAXSizeAttribute as CFString, val)
}

// MARK: - App & Trust Resolution

private func matchRunningApps(_ query: String) -> [NSRunningApplication] {
    let needle = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    guard !needle.isEmpty else { return [] }
    let guiApps = NSWorkspace.shared.runningApplications.filter {
        !$0.isTerminated && $0.activationPolicy != .prohibited
    }
    let sortRegularFirst: (NSRunningApplication, NSRunningApplication) -> Bool = {
        ($0.activationPolicy == .regular ? 0 : 1) < ($1.activationPolicy == .regular ? 0 : 1)
    }
    let exact = guiApps.filter {
        ($0.bundleIdentifier?.lowercased() == needle) || ($0.localizedName?.lowercased() == needle)
    }.sorted(by: sortRegularFirst)
    if !exact.isEmpty { return exact }
    return guiApps.filter {
        ($0.bundleIdentifier?.lowercased().contains(needle) == true)
            || ($0.localizedName?.lowercased().contains(needle) == true)
    }.sorted(by: sortRegularFirst)
}

private func requireAXTrusted(detailed: Bool = false) {
    guard AXIsProcessTrusted() else {
        let msg = detailed
            ? "Accessibility permission is not granted to CAOS Runner.app (run `caos-ax status --prompt` and allow CAOS Runner in System Settings -> Privacy & Security -> Accessibility)"
            : "Accessibility permission is not granted to CAOS Runner.app"
        failJSON(msg, code: 2, extra: ["ax_trusted": false])
    }
}

private func requireRunningApps(_ appSpec: String?, command: String, detailedTrust: Bool = false) -> (String, [NSRunningApplication]) {
    requireAXTrusted(detailed: detailedTrust)
    guard let appQuery = appSpec, !appQuery.isEmpty else {
        failJSON("\(command) requires --app <AppNameOrBundleID>")
    }
    let matches = matchRunningApps(appQuery)
    guard !matches.isEmpty else {
        failJSON("no running application matching '\(appQuery)'")
    }
    return (appQuery, matches)
}

private func resolveApplicationURL(appSpec: String?, targetURL: URL) -> URL? {
    if let raw = appSpec?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty {
        if let byBundle = NSWorkspace.shared.urlForApplication(withBundleIdentifier: raw),
           byBundle.pathExtension.lowercased() == "app" {
            return byBundle
        }
        let name = raw.hasSuffix(".app") ? String(raw.dropLast(4)) : raw
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        for candidate in [
            "/Applications/\(name).app",
            "/System/Applications/\(name).app",
            "/System/Volumes/Preboot/Cryptexes/App/System/Applications/\(name).app",
            "\(home)/Applications/\(name).app",
        ] where FileManager.default.fileExists(atPath: candidate) {
            return URL(fileURLWithPath: candidate)
        }
        if let running = matchRunningApps(raw).first(where: {
            $0.activationPolicy == .regular && $0.bundleURL?.pathExtension.lowercased() == "app"
        }), let bundleURL = running.bundleURL {
            return bundleURL
        }
        return nil
    }
    return NSWorkspace.shared.urlForApplication(toOpen: targetURL)
}

// MARK: - Active Displays (Quartz Top-Left Coordinates)

private func activeScreensJSON() -> [[String: Any]] {
    var count: UInt32 = 0
    guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else { return [] }
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
    guard CGGetActiveDisplayList(count, &ids, &count) == .success else { return [] }
    return ids.prefix(Int(count)).map { id in
        let b = CGDisplayBounds(id)
        var entry = rectJSON(b.origin, b.size)
        entry["id"] = Int(id)
        entry["main"] = CGDisplayIsMain(id) != 0
        return entry
    }
}

// MARK: - Subcommands

private func cmdStatus(args: [String]) -> Never {
    var prompt = false
    for arg in args {
        if arg == "--prompt" { prompt = true }
        else { failJSON("unknown argument for status: \(arg)") }
    }
    let axTrusted = prompt
        ? AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
        : AXIsProcessTrusted()
    let onConsole = ((CGSessionCopyCurrentDictionary() as? [String: Any])?[kCGSessionOnConsoleKey as String] as? Bool) ?? false
    let front = NSWorkspace.shared.frontmostApplication
    emitJSON([
        "ok": true,
        "ax_trusted": axTrusted,
        "screen_capture_trusted": CGPreflightScreenCaptureAccess(),
        "on_console": onConsole,
        "frontmost_app": (front?.localizedName as Any?) ?? NSNull(),
        "frontmost_bundle_id": (front?.bundleIdentifier as Any?) ?? NSNull(),
        "screens": activeScreensJSON(),
    ])
}

private func hasOnscreenLayer0Window(pid: pid_t) -> Bool {
    guard let infoList = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
        return false
    }
    return infoList.contains { entry in
        ((entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == pid)
            && ((entry[kCGWindowLayer as String] as? NSNumber)?.intValue == 0)
    }
}

private func cmdOpenURL(args: [String]) -> Never {
    var reader = FlagReader(args: args, command: "open-url")
    var urlString: String?
    var appSpec: String?
    var waitMs = 4000
    while let a = reader.nextFlag() {
        switch a {
        case "--app": appSpec = reader.stringValue(a)
        case "--wait-ms":
            waitMs = min(reader.intValue(a, where: { $0 >= 0 }, message: "--wait-ms requires a non-negative integer"), 15000)
        default:
            if a.hasPrefix("-") { failJSON("unknown flag for open-url: \(a)") }
            if urlString != nil { failJSON("unexpected extra positional argument: \(a)") }
            urlString = a
        }
    }
    guard let rawURL = urlString,
          let parsed = URL(string: rawURL),
          let scheme = parsed.scheme?.lowercased(),
          scheme == "http" || scheme == "https" else {
        failJSON("open-url requires a valid http:// or https:// URL")
    }
    guard let appURL = resolveApplicationURL(appSpec: appSpec, targetURL: parsed) else {
        failJSON("unable to resolve browser application for URL (pass --app <AppNameOrBundleID>)")
    }

    let config = NSWorkspace.OpenConfiguration()
    config.activates = true
    var launchedApp: NSRunningApplication?
    var launchErr: Error?
    var finished = false

    NSWorkspace.shared.open([parsed], withApplicationAt: appURL, configuration: config) { app, err in
        launchedApp = app
        launchErr = err
        finished = true
    }

    let openDeadline = Date().addingTimeInterval(10.0)
    while !finished && Date() < openDeadline {
        _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
    }
    if let err = launchErr {
        failJSON("failed opening URL via \(appURL.path): \(err.localizedDescription)")
    }
    guard let running = launchedApp else {
        failJSON("timed out waiting for NSWorkspace.open completion for \(appURL.path)")
    }

    let pid = running.processIdentifier
    var windowReady = hasOnscreenLayer0Window(pid: pid)
    if !windowReady && waitMs > 0 {
        let pollDeadline = Date().addingTimeInterval(Double(waitMs) / 1000.0)
        while !windowReady && Date() < pollDeadline {
            Thread.sleep(forTimeInterval: 0.08)
            windowReady = hasOnscreenLayer0Window(pid: pid)
        }
    }

    emitJSON([
        "ok": true,
        "url": rawURL,
        "app": running.localizedName ?? appURL.deletingPathExtension().lastPathComponent,
        "bundle_id": (running.bundleIdentifier as Any?) ?? NSNull(),
        "pid": Int(pid),
        "window_ready": windowReady,
    ])
}

private func cmdWindows(args: [String]) -> Never {
    var reader = FlagReader(args: args, command: "windows")
    var appFilter: String?
    while let a = reader.nextFlag() {
        switch a {
        case "--app": appFilter = reader.stringValue(a)
        default: reader.unknown(a)
        }
    }

    let runningByPID: [pid_t: NSRunningApplication] = Dictionary(
        uniqueKeysWithValues: NSWorkspace.shared.runningApplications.map { ($0.processIdentifier, $0) }
    )
    let filterNeedle = appFilter?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    let axTrusted = AXIsProcessTrusted()

    var cgWindows: [[String: Any]] = []
    if let infoList = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] {
        for entry in infoList where ((entry[kCGWindowLayer as String] as? NSNumber)?.intValue ?? -1) == 0 {
            let pid = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value ?? -1
            let ownerName = (entry[kCGWindowOwnerName as String] as? String) ?? ""
            let bundleID = runningByPID[pid]?.bundleIdentifier ?? ""
            if let needle = filterNeedle, !needle.isEmpty,
               !ownerName.lowercased().contains(needle) && !bundleID.lowercased().contains(needle) {
                continue
            }
            var boundsDict: [String: Any] = [:]
            if let rawBounds = entry[kCGWindowBounds as String] as? NSDictionary,
               let rect = CGRect(dictionaryRepresentation: rawBounds) {
                boundsDict = rectJSON(rect.origin, rect.size)
            }
            cgWindows.append([
                "window_id": (entry[kCGWindowNumber as String] as? NSNumber)?.intValue ?? 0,
                "pid": Int(pid),
                "app": ownerName,
                "bundle_id": bundleID.isEmpty ? (NSNull() as Any) : bundleID,
                "title": (entry[kCGWindowName as String] as? String) ?? "",
                "bounds": boundsDict,
            ])
        }
    }

    var axWindowsOut: [[String: Any]] = []
    if axTrusted {
        let candidateApps: [NSRunningApplication]
        if let f = appFilter, !f.isEmpty {
            candidateApps = matchRunningApps(f)
        } else {
            let pids = Set(cgWindows.compactMap { ($0["pid"] as? Int).map { pid_t($0) } })
            candidateApps = pids.compactMap { runningByPID[$0] }
        }
        for app in candidateApps {
            let appAX = AXUIElementCreateApplication(app.processIdentifier)
            for (idx, win) in axChildren(appAX, kAXWindowsAttribute as String).enumerated() {
                var item = rectJSON(axPoint(win) ?? .zero, axSize(win) ?? .zero)
                item["index"] = idx
                item["pid"] = Int(app.processIdentifier)
                item["app"] = app.localizedName ?? ""
                item["bundle_id"] = (app.bundleIdentifier as Any?) ?? NSNull()
                item["title"] = axString(win, kAXTitleAttribute as String) ?? ""
                axWindowsOut.append(item)
            }
        }
    }

    emitJSON([
        "ok": true,
        "ax_trusted": axTrusted,
        "cg_windows": cgWindows,
        "ax_windows": axWindowsOut,
    ])
}

private func cmdMoveWindow(args: [String]) -> Never {
    var reader = FlagReader(args: args, command: "move-window")
    var appSpec: String?
    var titleSubstr: String?
    var winIndex = 0
    var targetX: Double?
    var targetY: Double?
    var targetW: Double?
    var targetH: Double?
    var animateSteps = 1
    var stepMs = 30

    while let a = reader.nextFlag() {
        switch a {
        case "--app": appSpec = reader.stringValue(a)
        case "--title": titleSubstr = reader.stringValue(a)
        case "--index": winIndex = reader.intValue(a, where: { $0 >= 0 }, message: "--index requires a non-negative integer")
        case "--x": targetX = reader.doubleValue(a, message: "--x requires a finite number")
        case "--y": targetY = reader.doubleValue(a, message: "--y requires a finite number")
        case "--width": targetW = reader.doubleValue(a, where: { $0.isFinite && $0 > 50 }, message: "--width requires a number > 50")
        case "--height": targetH = reader.doubleValue(a, where: { $0.isFinite && $0 > 50 }, message: "--height requires a number > 50")
        case "--animate-steps": animateSteps = reader.intValue(a, where: { (1...60).contains($0) }, message: "--animate-steps must be between 1 and 60")
        case "--step-ms": stepMs = reader.intValue(a, where: { (10...100).contains($0) }, message: "--step-ms must be between 10 and 100")
        default: reader.unknown(a)
        }
    }

    let (appQuery, matches) = requireRunningApps(appSpec, command: "move-window", detailedTrust: true)
    guard let endX = targetX, let endY = targetY else {
        failJSON("move-window requires both --x <num> and --y <num>")
    }
    if animateSteps * stepMs > 5000 {
        stepMs = max(10, 5000 / animateSteps)
    }

    var selected: (NSRunningApplication, AXUIElement, AXUIElement)?
    for candidate in matches {
        let appAX = AXUIElementCreateApplication(candidate.processIdentifier)
        let wins = axChildren(appAX, kAXWindowsAttribute as String)
        if wins.isEmpty { continue }
        if let needle = titleSubstr?.lowercased(), !needle.isEmpty {
            if let hit = wins.first(where: { (axString($0, kAXTitleAttribute as String) ?? "").lowercased().contains(needle) }) {
                selected = (candidate, appAX, hit)
                break
            }
        } else if winIndex < wins.count {
            selected = (candidate, appAX, wins[winIndex])
            break
        }
    }
    guard let (app, appAX, win) = selected else {
        failJSON("no matching Accessibility window found for '\(appQuery)'")
    }

    _ = app.activate()
    _ = AXUIElementSetAttributeValue(appAX, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
    _ = AXUIElementPerformAction(win, kAXRaiseAction as CFString)

    let beforePt = axPoint(win) ?? .zero
    let beforeSz = axSize(win) ?? .zero
    let beforeTitle = axString(win, kAXTitleAttribute as String) ?? ""

    if targetW != nil || targetH != nil {
        _ = axSetSize(win, CGSize(width: targetW ?? Double(beforeSz.width), height: targetH ?? Double(beforeSz.height)))
    }

    let startX = Double(beforePt.x)
    let startY = Double(beforePt.y)
    var lastErr: AXError = .success
    if animateSteps <= 1 {
        lastErr = axSetPoint(win, CGPoint(x: endX, y: endY))
    } else {
        for step in 1...animateSteps {
            let t = Double(step) / Double(animateSteps)
            let eased = t * t * (3.0 - 2.0 * t)
            lastErr = axSetPoint(win, CGPoint(x: startX + (endX - startX) * eased, y: startY + (endY - startY) * eased))
            if step < animateSteps {
                Thread.sleep(forTimeInterval: Double(stepMs) / 1000.0)
            }
        }
    }
    if let w = targetW, let h = targetH {
        _ = axSetSize(win, CGSize(width: w, height: h))
    }

    Thread.sleep(forTimeInterval: 0.05)
    let afterPt = axPoint(win) ?? beforePt
    let afterSz = axSize(win) ?? beforeSz
    let moved = hypot(Double(afterPt.x - beforePt.x), Double(afterPt.y - beforePt.y)) >= 1.0
        || (hypot(Double(afterPt.x) - endX, Double(afterPt.y) - endY) < 2.0)

    emitJSON([
        "ok": lastErr == .success,
        "ax_error": Int(lastErr.rawValue),
        "app": app.localizedName ?? appQuery,
        "bundle_id": (app.bundleIdentifier as Any?) ?? NSNull(),
        "pid": Int(app.processIdentifier),
        "title": axString(win, kAXTitleAttribute as String) ?? beforeTitle,
        "before": rectJSON(beforePt, beforeSz),
        "after": rectJSON(afterPt, afterSz),
        "moved": moved,
    ])
}

private func dumpAXTree(_ element: AXUIElement, depth: Int, maxDepth: Int, budget: inout Int) -> [String: Any] {
    budget -= 1
    let role = axString(element, kAXRoleAttribute as String) ?? "AXUnknown"
    let title = axString(element, kAXTitleAttribute as String)
        ?? axString(element, kAXDescriptionAttribute as String)
        ?? ""
    var node: [String: Any] = ["role": role]
    if !title.isEmpty { node["title"] = title }
    if let pt = axPoint(element), let sz = axSize(element) {
        node["frame"] = rectJSON(pt, sz)
    }
    if depth < maxDepth && budget > 0 {
        var childNodes: [[String: Any]] = []
        for child in axChildren(element) {
            if budget <= 0 { break }
            childNodes.append(dumpAXTree(child, depth: depth + 1, maxDepth: maxDepth, budget: &budget))
        }
        if !childNodes.isEmpty { node["children"] = childNodes }
    }
    return node
}

private func cmdTree(args: [String]) -> Never {
    var reader = FlagReader(args: args, command: "tree")
    var appSpec: String?
    var maxDepth = 3
    while let a = reader.nextFlag() {
        switch a {
        case "--app": appSpec = reader.stringValue(a)
        case "--depth": maxDepth = reader.intValue(a, where: { (1...5).contains($0) }, message: "--depth must be between 1 and 5")
        default: reader.unknown(a)
        }
    }
    let (appQuery, matches) = requireRunningApps(appSpec, command: "tree")
    let app = matches[0]
    var budget = 250
    let rootNode = dumpAXTree(AXUIElementCreateApplication(app.processIdentifier), depth: 0, maxDepth: maxDepth, budget: &budget)
    emitJSON([
        "ok": true,
        "app": app.localizedName ?? appQuery,
        "bundle_id": (app.bundleIdentifier as Any?) ?? NSNull(),
        "pid": Int(app.processIdentifier),
        "nodes_visited": 250 - budget,
        "tree": rootNode,
    ])
}

private func findElementToPress(
    _ element: AXUIElement,
    roleFilter: String?,
    titleNeedle: String,
    depth: Int,
    budget: inout Int
) -> AXUIElement? {
    if budget <= 0 || depth > 8 { return nil }
    budget -= 1
    let role = axString(element, kAXRoleAttribute as String) ?? ""
    let labels = [
        axString(element, kAXTitleAttribute as String),
        axString(element, kAXDescriptionAttribute as String),
        axString(element, kAXValueAttribute as String),
    ].compactMap { $0?.lowercased() }

    if (roleFilter == nil || role.lowercased() == roleFilter!.lowercased())
        && labels.contains(where: { $0.contains(titleNeedle) }) {
        return element
    }
    for child in axChildren(element) {
        if let found = findElementToPress(child, roleFilter: roleFilter, titleNeedle: titleNeedle, depth: depth + 1, budget: &budget) {
            return found
        }
    }
    return nil
}

private func cmdPress(args: [String]) -> Never {
    var reader = FlagReader(args: args, command: "press")
    var appSpec: String?
    var roleFilter: String?
    var titleQuery: String?
    while let a = reader.nextFlag() {
        switch a {
        case "--app": appSpec = reader.stringValue(a)
        case "--role": roleFilter = reader.stringValue(a)
        case "--title": titleQuery = reader.stringValue(a)
        default: reader.unknown(a)
        }
    }
    let (appQuery, matches) = requireRunningApps(appSpec, command: "press")
    guard let needle = titleQuery?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !needle.isEmpty else {
        failJSON("press requires --title <substring>")
    }
    let app = matches[0]
    var budget = 500
    guard let target = findElementToPress(AXUIElementCreateApplication(app.processIdentifier), roleFilter: roleFilter, titleNeedle: needle, depth: 0, budget: &budget) else {
        failJSON("no AX element matching title '\(needle)' in '\(appQuery)'")
    }
    let err = AXUIElementPerformAction(target, kAXPressAction as CFString)
    if err != .success {
        failJSON("AXUIElementPerformAction(kAXPressAction) failed with code \(err.rawValue)")
    }
    emitJSON([
        "ok": true,
        "app": app.localizedName ?? appQuery,
        "pid": Int(app.processIdentifier),
        "role": axString(target, kAXRoleAttribute as String) ?? "",
        "title": axString(target, kAXTitleAttribute as String) ?? axString(target, kAXDescriptionAttribute as String) ?? "",
    ])
}

// MARK: - Entrypoint

let argv = Array(CommandLine.arguments.dropFirst())
guard let sub = argv.first else {
    failJSON("usage: caos-ax <status|open-url|windows|move-window|tree|press> [options]")
}
let rest = Array(argv.dropFirst())
switch sub {
case "status": cmdStatus(args: rest)
case "open-url": cmdOpenURL(args: rest)
case "windows": cmdWindows(args: rest)
case "move-window": cmdMoveWindow(args: rest)
case "tree": cmdTree(args: rest)
case "press": cmdPress(args: rest)
case "-h", "--help", "help":
    emitJSON([
        "ok": true,
        "commands": [
            "status [--prompt]",
            "open-url <url> [--app <App>] [--wait-ms <ms>]",
            "windows [--app <App>]",
            "move-window --app <App> [--title <substr>] [--index <n>] --x <num> --y <num> [--width <w> --height <h>] [--animate-steps <1..60> --step-ms <10..100>]",
            "tree --app <App> [--depth <1..5>]",
            "press --app <App> [--role <AXRole>] --title <substr>",
        ],
    ])
default:
    failJSON("unknown subcommand '\(sub)'")
}
