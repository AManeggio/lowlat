import AppKit
import SwiftUI
import Security

final class Host: ObservableObject {
    @Published var running = false
    @Published var status = "Stopped"
    @Published var name = UserDefaults.standard.string(forKey: "name") ?? "My Mac"
    @Published var size = UserDefaults.standard.string(forKey: "size") ?? "1280x720"
    @Published var fps = UserDefaults.standard.integer(forKey: "fps") == 0 ? 60 : UserDefaults.standard.integer(forKey: "fps")
    @Published var bitrate = UserDefaults.standard.integer(forKey: "bitrate") == 0 ? 10 : UserDefaults.standard.integer(forKey: "bitrate")
    @Published var codec = UserDefaults.standard.string(forKey: "codec") ?? "h264"
    @Published var output = UserDefaults.standard.string(forKey: "output") ?? ""
    @Published var displayMode = UserDefaults.standard.string(forKey: "displayMode") ?? ""
    @Published var allowResize = UserDefaults.standard.bool(forKey: "allowResize")
    @Published private(set) var token = ""
    @Published var email = ""
    @Published var password = ""
    @Published var twoFactor = ""
    @Published var accountMessage = ""
    @Published var authenticating = false
    private var process: Process?
    private let service = "com.lowlat.host.session"

    init() { token = readToken() }
    var executable: URL { Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/lowlatd") }
    func readToken() -> String {
        let query: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: "session", kSecReturnData as String: true]
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess, let data = result as? Data else { return "" }
        return String(data: data, encoding: .utf8) ?? ""
    }
    func save() -> Bool {
        let defaults = UserDefaults.standard
        for (key, value) in [("name", name), ("size", size), ("codec", codec), ("output", output), ("displayMode", displayMode)] { defaults.set(value, forKey: key) }
        defaults.set(fps, forKey: "fps"); defaults.set(bitrate, forKey: "bitrate"); defaults.set(allowResize, forKey: "allowResize")
        return true
    }

    private var keychainQuery: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: "session"]
    }

    private func storeToken(_ value: String) -> Bool {
        let data = Data(value.utf8)
        let result = SecItemUpdate(keychainQuery as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        let final = result == errSecItemNotFound ? SecItemAdd(keychainQuery.merging([kSecValueData as String: data]) { _, new in new } as CFDictionary, nil) : result
        guard final == errSecSuccess else {
            accountMessage = "Could not save the session in Keychain (\(final))."
            return false
        }
        token = value
        return true
    }

    private func request(_ method: String, path: String, body: [String: Any]? = nil, session: String? = nil) async throws -> (Int, [String: Any]) {
        let configured = ProcessInfo.processInfo.environment["KESSEL_API_SERVER"]?.trimmingCharacters(in: .whitespacesAndNewlines)
        var base = configured.flatMap { $0.isEmpty ? nil : $0 } ?? "https://kessel-api.parsec.app"
        if !base.contains("://") { base = "https://" + base }
        guard let url = URL(string: base.trimmingCharacters(in: CharacterSet(charactersIn: "/")) + path), url.scheme == "https" else {
            throw NSError(domain: "Lowlat", code: 1, userInfo: [NSLocalizedDescriptionKey: "The login server must use HTTPS."])
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.timeoutInterval = 30
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let body {
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        if let session { request.setValue("Bearer " + session, forHTTPHeaderField: "Authorization") }
        let (data, response) = try await URLSession.shared.data(for: request)
        guard let response = response as? HTTPURLResponse else {
            throw NSError(domain: "Lowlat", code: 2, userInfo: [NSLocalizedDescriptionKey: "The login server returned an invalid response."])
        }
        let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
        return (response.statusCode, object)
    }

    private func refusal(_ status: Int, _ response: [String: Any]) -> String {
        let codes = (response["codes"] as? [[String: Any]] ?? []).compactMap { $0["type"] as? String }
        if status == 403 && codes.contains("ip_unverified") {
            return "Check your email to confirm this address, then sign in again."
        }
        let reason = (response["error"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? codes.joined(separator: ", ")
        return reason.isEmpty ? "Sign-in failed (HTTP \(status))." : "Sign-in failed (HTTP \(status)): \(reason)"
    }

    @MainActor func signIn() async {
        let address = email.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !address.isEmpty, !password.isEmpty else { accountMessage = "Enter your email and password."; return }
        guard !authenticating else { return }
        authenticating = true
        accountMessage = "Signing in…"
        var body: [String: Any] = ["email": address, "password": password, "session_scopes": ["ws.host", "ws.client", "api.writer"]]
        let code = twoFactor.trimmingCharacters(in: .whitespacesAndNewlines)
        if !code.isEmpty { body["tfa"] = code }
        defer { authenticating = false; password = ""; twoFactor = "" }
        do {
            let (status, response) = try await request("POST", path: "/v2/auth", body: body)
            guard (status == 200 || status == 201), let session = response["session_id"] as? String, !session.isEmpty else {
                accountMessage = refusal(status, response)
                return
            }
            if storeToken(session) { accountMessage = "Signed in. You can start hosting." }
        } catch {
            accountMessage = "Could not reach the login server: \(error.localizedDescription)"
        }
    }

    @MainActor func signOut() async {
        guard !token.isEmpty, !authenticating else { return }
        guard !running else { accountMessage = "Stop hosting before signing out."; return }
        authenticating = true
        accountMessage = "Signing out…"
        defer { authenticating = false }
        do {
            let (status, _) = try await request("DELETE", path: "/auth/sessions", session: token)
            guard status == 204 || status == 401 || status == 404 else {
                accountMessage = "Could not revoke the session (HTTP \(status)). Try again."
                return
            }
            let result = SecItemDelete(keychainQuery as CFDictionary)
            guard result == errSecSuccess || result == errSecItemNotFound else {
                token = ""
                accountMessage = "Session revoked, but Keychain could not remove it (\(result)). Remove the Lowlat session from Keychain Access."
                return
            }
            token = ""
            accountMessage = "Signed out."
        } catch {
            accountMessage = "Could not reach the login server: \(error.localizedDescription)"
        }
    }
    func start() {
        guard process == nil, save() else { return }
        guard !token.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { status = "Sign in through Settings"; return }
        let task = Process(); task.executableURL = executable
        var args = ["--name", name, "--fps", String(fps), "--bitrate", String(bitrate), "--codec", codec]
        if !size.isEmpty { args += ["--stream-size", size] }
        if !output.isEmpty { args += ["--output", output] }
        if !displayMode.isEmpty { args += ["--display-mode", displayMode] }
        if allowResize { args.append("--allow-display-resize") }
        task.arguments = args
        var environment = ProcessInfo.processInfo.environment; environment["KESSEL_SESSION"] = token.trimmingCharacters(in: .whitespacesAndNewlines); task.environment = environment
        let pipe = Pipe(); task.standardError = pipe; task.standardOutput = pipe
        pipe.fileHandleForReading.readabilityHandler = { handle in
            let data = handle.availableData
            guard !data.isEmpty, let line = String(data: data, encoding: .utf8)?.split(whereSeparator: \.isNewline).last else { return }
            let message = String(line)
            DispatchQueue.main.async { if self.process === task { self.status = message } }
        }
        task.terminationHandler = { _ in
            pipe.fileHandleForReading.readabilityHandler = nil
            DispatchQueue.main.async { if self.process === task { self.process = nil; self.running = false; self.status = task.terminationStatus == 0 ? "Stopped" : "Host exited (\(task.terminationStatus))" } }
        }
        do { try task.run(); process = task; running = true; status = "Starting host…" } catch { status = "Could not start host: \(error.localizedDescription)" }
    }
    func stop() { if let process, process.isRunning { process.interrupt(); status = "Stopping…" } }
    func permissions() {
        let task = Process(); task.executableURL = executable; task.arguments = ["--request-permissions"]
        do { try task.run() } catch { status = error.localizedDescription }
    }
}

struct SettingsView: View {
    @ObservedObject var host: Host
    var body: some View {
        Form {
            Section("Account") {
                if host.token.isEmpty {
                    TextField("Email", text: $host.email)
                        .textContentType(.username)
                    SecureField("Password", text: $host.password)
                        .textContentType(.password)
                    SecureField("Two-factor code (optional)", text: $host.twoFactor)
                    Button("Sign In") { Task { await host.signIn() } }
                        .disabled(host.authenticating)
                } else {
                    HStack {
                        Text("Signed in")
                        Spacer()
                        Button("Sign Out") { Task { await host.signOut() } }
                            .disabled(host.authenticating || host.running)
                    }
                }
                if !host.accountMessage.isEmpty {
                    Text(host.accountMessage).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                }
            }
            Section("Video") {
                TextField("Host name", text: $host.name)
                TextField("Stream size", text: $host.size, prompt: Text("Native"))
                Picker("Frame rate", selection: $host.fps) { Text("30 fps").tag(30); Text("60 fps").tag(60); Text("120 fps").tag(120) }
                Stepper("Bitrate: \(host.bitrate) Mbps", value: $host.bitrate, in: 1...100)
                Picker("Codec", selection: $host.codec) { Text("H.264").tag("h264"); Text("HEVC").tag("hevc") }
            }
            Section("Display") {
                TextField("Output ID", text: $host.output, prompt: Text("Main display"))
                TextField("Display mode", text: $host.displayMode, prompt: Text("Unchanged"))
                Toggle("Allow owner to resize display", isOn: $host.allowResize)
            }
            HStack { Button("Request Permissions") { host.permissions() }; Spacer(); Button("Save") { _ = host.save() }.keyboardShortcut(.defaultAction) }
            Text(host.running ? "Stop and restart the host to apply changes." : host.status).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
        }.formStyle(.grouped).frame(width: 480, height: 650)
    }
}

@main struct LowlatApp: App {
    @StateObject private var host = Host()
    @Environment(\.openWindow) private var openWindow
    var body: some Scene {
        MenuBarExtra("Lowlat", systemImage: host.running ? "display.and.arrow.down" : "display") {
            Text(host.running ? "Host running" : "Host stopped")
            Button(host.running ? "Stop Hosting" : "Start Hosting") { host.running ? host.stop() : host.start() }
            Button("Settings…") { NSApp.activate(ignoringOtherApps: true); openWindow(id: "settings") }.keyboardShortcut(",")
            Divider()
            Button("Quit Lowlat") { host.stop(); NSApplication.shared.terminate(nil) }.keyboardShortcut("q")
        }
        Window("Lowlat Settings", id: "settings") { SettingsView(host: host) }.windowResizability(.contentSize)
    }
}
