import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

// MARK: - JSON & Error Helpers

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
    for (k, v) in extra {
        payload[k] = v
    }
    emitJSON(payload, exitCode: code)
}

private func roundCoord(_ v: CGFloat) -> Double {
    return (Double(v) * 10.0).rounded() / 10.0
}

// MARK: - AX Attribute Helpers (Quartz top-left coordinate system)

private func axCopyValue(_ element: AXUIElement, _ attr: String) -> CFTypeRef? {
    var value: CFTypeRef?
    let err = AXUIElementCopyAttributeValue(element, attr as CFString, &value)
    return err == .success ? value : nil
}

private func axString(_ element: AXUIElement, _ attr: String) -> String? {
    guard let raw = axCopyValue(element, attr) else { return nil }
    if let s = raw as? String { return s }
    return nil
}

private func axChildren(_ element: AXUIElement, _ attr: String = kAXChildrenAttribute as String) -> [AXUIElement] {
    guard let raw = axCopyValue(element, attr) else { return [] }
    if let arr = raw as? [AXUIElement] {
        return arr
    }
    return []
}

private func axPoint(_ element: AXUIElement, _ attr: String = kAXPositionAttribute as String) -> CGPoint? {
    guard let raw = axCopyValue(element, attr),
          CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
    let axVal = raw as! AXValue
    var pt = CGPoint.zero
    return AXValueGetValue(axVal, .cgPoint, &pt) ? pt : nil
}

private func axSize(_ element: AXUIElement, _ attr: String = kAXSizeAttribute as String) -> CGSize? {
    guard let raw = axCopyValue(element, attr),
          CFGetTypeID(raw) == AXValueGetTypeID() else { return nil }
    let axVal = raw as! AXValue
    var sz = CGSize.zero
    return AXValueGetValue(axVal, .cgSize, &sz) ? sz : nil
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

// MARK: - App Resolution

private func matchRunningApps(_ query: String) -> [NSRunningApplication] {
    let needle = query.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    guard !needle.isEmpty else { return [] }
    let guiApps = NSWorkspace.shared.runningApplications.filter {
        !$0.isTerminated && $0.activationPolicy != .prohibited
    }
    let sortRegularFirst: (NSRunningApplication, NSRunningApplication) -> Bool = { a, b in
        let ar = (a.activationPolicy == .regular) ? 0 : 1
        let br = (b.activationPolicy == .regular) ? 0 : 1
        return ar < br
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

private func resolveApplicationURL(appSpec: String?, targetURL: URL) -> URL? {
    if let raw = appSpec?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty {
        if let byBundle = NSWorkspace.shared.urlForApplication(withBundleIdentifier: raw),
           byBundle.pathExtension.lowercased() == "app" {
            return byBundle
        }
        let name = raw.hasSuffix(".app") ? String(raw.dropLast(4)) : raw
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let candidates = [
            "/Applications/\(name).app",
            "/System/Applications/\(name).app",
            "/System/Volumes/Preboot/Cryptexes/App/System/Applications/\(name).app",
            "\(home)/Applications/\(name).app",
        ]
        for candidate in candidates where FileManager.default.fileExists(atPath: candidate) {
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
    guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else {
        return []
    }
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
    guard CGGetActiveDisplayList(count, &ids, &count) == .success else {
        return []
    }
    return ids.prefix(Int(count)).map { id in
        let b = CGDisplayBounds(id)
        return [
            "id": Int(id),
            "main": CGDisplayIsMain(id) != 0,
            "x": roundCoord(b.origin.x),
            "y": roundCoord(b.origin.y),
            "width": roundCoord(b.size.width),
            "height": roundCoord(b.size.height),
        ]
    }
}

// MARK: - Subcommands

private func cmdStatus(args: [String]) -> Never {
    var prompt = false
    for arg in args {
        if arg == "--prompt" {
            prompt = true
        } else {
            failJSON("unknown argument for status: \(arg)")
        }
    }
    let axTrusted: Bool
    if prompt {
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        let opts = [key: true] as CFDictionary
        axTrusted = AXIsProcessTrustedWithOptions(opts)
    } else {
        axTrusted = AXIsProcessTrusted()
    }
    let screenTrusted = CGPreflightScreenCaptureAccess()
    var onConsole = false
    if let session = CGSessionCopyCurrentDictionary() as? [String: Any],
       let flag = session[kCGSessionOnConsoleKey as String] as? Bool {
        onConsole = flag
    }
    let front = NSWorkspace.shared.frontmostApplication
    emitJSON([
        "ok": true,
        "ax_trusted": axTrusted,
        "screen_capture_trusted": screenTrusted,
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
    for entry in infoList {
        let ownerPid = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value ?? -1
        let layer = (entry[kCGWindowLayer as String] as? NSNumber)?.intValue ?? -1
        if ownerPid == pid && layer == 0 {
            return true
        }
    }
    return false
}

private func cmdOpenURL(args: [String]) -> Never {
    var urlString: String?
    var appSpec: String?
    var waitMs = 4000
    var i = 0
    while i < args.count {
        let a = args[i]
        switch a {
        case "--app":
            guard i + 1 < args.count else { failJSON("--app requires a value") }
            appSpec = args[i + 1]
            i += 2
        case "--wait-ms":
            guard i + 1 < args.count, let v = Int(args[i + 1]), v >= 0 else {
                failJSON("--wait-ms requires a non-negative integer")
            }
            waitMs = min(v, 15000)
            i += 2
        default:
            if a.hasPrefix("-") {
                failJSON("unknown flag for open-url: \(a)")
            }
            if urlString != nil {
                failJSON("unexpected extra positional argument: \(a)")
            }
            urlString = a
            i += 1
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
    var appFilter: String?
    var i = 0
    while i < args.count {
        switch args[i] {
        case "--app":
            guard i + 1 < args.count else { failJSON("--app requires a value") }
            appFilter = args[i + 1]
            i += 2
        default:
            failJSON("unknown argument for windows: \(args[i])")
        }
    }

    let runningByPID: [pid_t: NSRunningApplication] = Dictionary(
        uniqueKeysWithValues: NSWorkspace.shared.runningApplications.map { ($0.processIdentifier, $0) }
    )
    let filterNeedle = appFilter?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    let axTrusted = AXIsProcessTrusted()

    var cgWindows: [[String: Any]] = []
    if let infoList = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] {
        for entry in infoList {
            let layer = (entry[kCGWindowLayer as String] as? NSNumber)?.intValue ?? -1
            if layer != 0 { continue }
            let pid = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value ?? -1
            let ownerName = (entry[kCGWindowOwnerName as String] as? String) ?? ""
            let bundleID = runningByPID[pid]?.bundleIdentifier ?? ""
            if let needle = filterNeedle, !needle.isEmpty {
                let matchesOwner = ownerName.lowercased().contains(needle)
                let matchesBundle = bundleID.lowercased().contains(needle)
                if !matchesOwner && !matchesBundle { continue }
            }
            var boundsDict: [String: Any] = [:]
            if let rawBounds = entry[kCGWindowBounds as String] as? NSDictionary,
               let rect = CGRect(dictionaryRepresentation: rawBounds) {
                boundsDict = [
                    "x": roundCoord(rect.origin.x),
                    "y": roundCoord(rect.origin.y),
                    "width": roundCoord(rect.size.width),
                    "height": roundCoord(rect.size.height),
                ]
            }
            let winNum = (entry[kCGWindowNumber as String] as? NSNumber)?.intValue ?? 0
            let title = (entry[kCGWindowName as String] as? String) ?? ""
            cgWindows.append([
                "window_id": winNum,
                "pid": Int(pid),
                "app": ownerName,
                "bundle_id": bundleID.isEmpty ? (NSNull() as Any) : bundleID,
                "title": title,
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
            let wins = axChildren(appAX, kAXWindowsAttribute as String)
            for (idx, win) in wins.enumerated() {
                let title = axString(win, kAXTitleAttribute as String) ?? ""
                let pt = axPoint(win) ?? .zero
                let sz = axSize(win) ?? .zero
                axWindowsOut.append([
                    "index": idx,
                    "pid": Int(app.processIdentifier),
                    "app": app.localizedName ?? "",
                    "bundle_id": (app.bundleIdentifier as Any?) ?? NSNull(),
                    "title": title,
                    "x": roundCoord(pt.x),
                    "y": roundCoord(pt.y),
                    "width": roundCoord(sz.width),
                    "height": roundCoord(sz.height),
                ])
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
    var appSpec: String?
    var titleSubstr: String?
    var winIndex = 0
    var targetX: Double?
    var targetY: Double?
    var targetW: Double?
    var targetH: Double?
    var animateSteps = 1
    var stepMs = 30

    var i = 0
    while i < args.count {
        let a = args[i]
        switch a {
        case "--app":
            guard i + 1 < args.count else { failJSON("--app requires a value") }
            appSpec = args[i + 1]
            i += 2
        case "--title":
            guard i + 1 < args.count else { failJSON("--title requires a value") }
            titleSubstr = args[i + 1]
            i += 2
        case "--index":
            guard i + 1 < args.count, let v = Int(args[i + 1]), v >= 0 else {
                failJSON("--index requires a non-negative integer")
            }
            winIndex = v
            i += 2
        case "--x":
            guard i + 1 < args.count, let v = Double(args[i + 1]), v.isFinite else {
                failJSON("--x requires a finite number")
            }
            targetX = v
            i += 2
        case "--y":
            guard i + 1 < args.count, let v = Double(args[i + 1]), v.isFinite else {
                failJSON("--y requires a finite number")
            }
            targetY = v
            i += 2
        case "--width":
            guard i + 1 < args.count, let v = Double(args[i + 1]), v.isFinite, v > 50 else {
                failJSON("--width requires a number > 50")
            }
            targetW = v
            i += 2
        case "--height":
            guard i + 1 < args.count, let v = Double(args[i + 1]), v.isFinite, v > 50 else {
                failJSON("--height requires a number > 50")
            }
            targetH = v
            i += 2
        case "--animate-steps":
            guard i + 1 < args.count, let v = Int(args[i + 1]), (1...60).contains(v) else {
                failJSON("--animate-steps must be between 1 and 60")
            }
            animateSteps = v
            i += 2
        case "--step-ms":
            guard i + 1 < args.count, let v = Int(args[i + 1]), (10...100).contains(v) else {
                failJSON("--step-ms must be between 10 and 100")
            }
            stepMs = v
            i += 2
        default:
            failJSON("unknown argument for move-window: \(a)")
        }
    }

    guard AXIsProcessTrusted() else {
        failJSON(
            "Accessibility permission is not granted to CAOS Runner.app (run `caos-ax status --prompt` and allow CAOS Runner in System Settings -> Privacy & Security -> Accessibility)",
            code: 2,
            extra: ["ax_trusted": false]
        )
    }
    guard let appQuery = appSpec, !appQuery.isEmpty else {
        failJSON("move-window requires --app <AppNameOrBundleID>")
    }
    guard let endX = targetX, let endY = targetY else {
        failJSON("move-window requires both --x <num> and --y <num>")
    }

    // Cap total animation time <= 5000ms.
    if animateSteps * stepMs > 5000 {
        stepMs = max(10, 5000 / animateSteps)
    }

    let matches = matchRunningApps(appQuery)
    guard !matches.isEmpty else {
        failJSON("no running application matching '\(appQuery)'")
    }

    var selectedApp: NSRunningApplication?
    var selectedWin: AXUIElement?
    var selectedAppAX: AXUIElement?
    for candidate in matches {
        let appAX = AXUIElementCreateApplication(candidate.processIdentifier)
        let wins = axChildren(appAX, kAXWindowsAttribute as String)
        if wins.isEmpty { continue }
        if let needle = titleSubstr?.lowercased(), !needle.isEmpty {
            if let hit = wins.first(where: { (axString($0, kAXTitleAttribute as String) ?? "").lowercased().contains(needle) }) {
                selectedApp = candidate
                selectedAppAX = appAX
                selectedWin = hit
                break
            }
        } else if winIndex < wins.count {
            selectedApp = candidate
            selectedAppAX = appAX
            selectedWin = wins[winIndex]
            break
        }
    }

    guard let app = selectedApp, let appAX = selectedAppAX, let win = selectedWin else {
        failJSON("no matching Accessibility window found for '\(appQuery)'")
    }

    _ = app.activate()
    _ = AXUIElementSetAttributeValue(appAX, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
    _ = AXUIElementPerformAction(win, kAXRaiseAction as CFString)

    let beforePt = axPoint(win) ?? .zero
    let beforeSz = axSize(win) ?? .zero
    let beforeTitle = axString(win, kAXTitleAttribute as String) ?? ""

    if let w = targetW, let h = targetH {
        _ = axSetSize(win, CGSize(width: w, height: h))
    } else if targetW != nil || targetH != nil {
        let w = targetW ?? Double(beforeSz.width)
        let h = targetH ?? Double(beforeSz.height)
        _ = axSetSize(win, CGSize(width: w, height: h))
    }

    let startX = Double(beforePt.x)
    let startY = Double(beforePt.y)
    var lastErr: AXError = .success
    if animateSteps <= 1 {
        lastErr = axSetPoint(win, CGPoint(x: endX, y: endY))
    } else {
        for step in 1...animateSteps {
            let t = Double(step) / Double(animateSteps)
            // Smoothstep easing for visible screen animation
            let eased = t * t * (3.0 - 2.0 * t)
            let curX = startX + (endX - startX) * eased
            let curY = startY + (endY - startY) * eased
            lastErr = axSetPoint(win, CGPoint(x: curX, y: curY))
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
        "before": [
            "x": roundCoord(beforePt.x),
            "y": roundCoord(beforePt.y),
            "width": roundCoord(beforeSz.width),
            "height": roundCoord(beforeSz.height),
        ],
        "after": [
            "x": roundCoord(afterPt.x),
            "y": roundCoord(afterPt.y),
            "width": roundCoord(afterSz.width),
            "height": roundCoord(afterSz.height),
        ],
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
        node["frame"] = [
            "x": roundCoord(pt.x),
            "y": roundCoord(pt.y),
            "width": roundCoord(sz.width),
            "height": roundCoord(sz.height),
        ]
    }
    if depth < maxDepth && budget > 0 {
        var childNodes: [[String: Any]] = []
        for child in axChildren(element) {
            if budget <= 0 { break }
            childNodes.append(dumpAXTree(child, depth: depth + 1, maxDepth: maxDepth, budget: &budget))
        }
        if !childNodes.isEmpty {
            node["children"] = childNodes
        }
    }
    return node
}

private func cmdTree(args: [String]) -> Never {
    var appSpec: String?
    var maxDepth = 3
    var i = 0
    while i < args.count {
        switch args[i] {
        case "--app":
            guard i + 1 < args.count else { failJSON("--app requires a value") }
            appSpec = args[i + 1]
            i += 2
        case "--depth":
            guard i + 1 < args.count, let v = Int(args[i + 1]), (1...5).contains(v) else {
                failJSON("--depth must be between 1 and 5")
            }
            maxDepth = v
            i += 2
        default:
            failJSON("unknown argument for tree: \(args[i])")
        }
    }
    guard AXIsProcessTrusted() else {
        failJSON("Accessibility permission is not granted to CAOS Runner.app", code: 2, extra: ["ax_trusted": false])
    }
    guard let appQuery = appSpec, !appQuery.isEmpty else {
        failJSON("tree requires --app <AppNameOrBundleID>")
    }
    guard let app = matchRunningApps(appQuery).first else {
        failJSON("no running application matching '\(appQuery)'")
    }
    let appAX = AXUIElementCreateApplication(app.processIdentifier)
    var budget = 250
    let rootNode = dumpAXTree(appAX, depth: 0, maxDepth: maxDepth, budget: &budget)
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

    let roleOK = roleFilter == nil || role.lowercased() == roleFilter!.lowercased()
    if roleOK && labels.contains(where: { $0.contains(titleNeedle) }) {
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
    var appSpec: String?
    var roleFilter: String?
    var titleQuery: String?
    var i = 0
    while i < args.count {
        switch args[i] {
        case "--app":
            guard i + 1 < args.count else { failJSON("--app requires a value") }
            appSpec = args[i + 1]
            i += 2
        case "--role":
            guard i + 1 < args.count else { failJSON("--role requires a value") }
            roleFilter = args[i + 1]
            i += 2
        case "--title":
            guard i + 1 < args.count else { failJSON("--title requires a value") }
            titleQuery = args[i + 1]
            i += 2
        default:
            failJSON("unknown argument for press: \(args[i])")
        }
    }
    guard AXIsProcessTrusted() else {
        failJSON("Accessibility permission is not granted to CAOS Runner.app", code: 2, extra: ["ax_trusted": false])
    }
    guard let appQuery = appSpec, !appQuery.isEmpty else {
        failJSON("press requires --app <AppNameOrBundleID>")
    }
    guard let needle = titleQuery?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !needle.isEmpty else {
        failJSON("press requires --title <substring>")
    }
    guard let app = matchRunningApps(appQuery).first else {
        failJSON("no running application matching '\(appQuery)'")
    }
    let appAX = AXUIElementCreateApplication(app.processIdentifier)
    var budget = 500
    guard let target = findElementToPress(appAX, roleFilter: roleFilter, titleNeedle: needle, depth: 0, budget: &budget) else {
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
case "status":
    cmdStatus(args: rest)
case "open-url":
    cmdOpenURL(args: rest)
case "windows":
    cmdWindows(args: rest)
case "move-window":
    cmdMoveWindow(args: rest)
case "tree":
    cmdTree(args: rest)
case "press":
    cmdPress(args: rest)
case "-h", "--help", "help":
    emitJSON([
        "ok": true,
        "commands": ["status [--prompt]", "open-url <url> [--app <App>] [--wait-ms <ms>]", "windows [--app <App>]", "move-window --app <App> [--title <substr>] [--index <n>] --x <num> --y <num> [--width <w> --height <h>] [--animate-steps <1..60> --step-ms <10..100>]", "tree --app <App> [--depth <1..5>]", "press --app <App> [--role <AXRole>] --title <substr>"],
    ])
default:
    failJSON("unknown subcommand '\(sub)'")
}
