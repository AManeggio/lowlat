import AppKit
import SwiftUI
import Security

struct VaultItem: Identifiable {
    let id: String
    let name: String
    let username: String
}

enum VaultState {
    case idle, checking, loggedOut, locked, choices, working
}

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
    @Published var vaultState: VaultState = .idle
    @Published var vaultEmail = ""
    @Published var vaultPassword = ""
    @Published var vaultCode = ""
    @Published var vaultMethod = "0"
    @Published var vaultItems: [VaultItem] = []
    @Published var vaultSelection = ""
    @Published var vaultMessage = ""
    private var vaultSession: String?
    private var codeSource: (id: String, rbw: Bool, session: String?, generated: String)?
    @Published private(set) var usesRBW = false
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
        var code = twoFactor.trimmingCharacters(in: .whitespacesAndNewlines)
        let source = codeSource
        defer { authenticating = false; password = ""; twoFactor = ""; codeSource = nil; vaultSession = nil }
        do {
            if let source, code == source.generated {
                // Regenerate immediately before sending because TOTP expires.
                code = try await Task.detached {
                    try Self.vaultCode(id: source.id, rbw: source.rbw, session: source.session)
                }.value
            }
            if !code.isEmpty { body["tfa"] = code }
            let (status, response) = try await request("POST", path: "/v2/auth", body: body)
            guard (status == 200 || status == 201), let session = response["session_id"] as? String, !session.isEmpty else {
                accountMessage = refusal(status, response)
                return
            }
            if storeToken(session) { accountMessage = "Signed in. You can start hosting." }
        } catch {
            accountMessage = "Sign-in failed: \(error.localizedDescription)"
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
    private static func cliPath(_ name: String) -> String? {
        let directories = (ProcessInfo.processInfo.environment["PATH"] ?? "").split(separator: ":").map(String.init)
            + ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
        return directories.map { URL(fileURLWithPath: $0).appendingPathComponent(name).path }
            .first { FileManager.default.isExecutableFile(atPath: $0) }
    }

    private static func runBW(_ arguments: [String], session: String? = nil, password: String? = nil) throws -> Data {
        guard let path = cliPath("bw") else {
            throw NSError(domain: "Bitwarden", code: 1, userInfo: [NSLocalizedDescriptionKey: "Bitwarden CLI (bw) was not found. Install it and try again."])
        }
        let task = Process()
        task.executableURL = URL(fileURLWithPath: path)
        task.arguments = arguments
        var environment = ProcessInfo.processInfo.environment
        if let session { environment["BW_SESSION"] = session }
        if let password { environment["LOWLAT_BW_PASSWORD"] = password }
        environment["BW_NOINTERACTION"] = "true"
        task.environment = environment
        task.standardInput = FileHandle.nullDevice
        let output = Pipe()
        task.standardOutput = output
        // Do not surface CLI output that might contain vault secrets.
        task.standardError = FileHandle.nullDevice
        try task.run()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        task.waitUntilExit()
        guard task.terminationStatus == 0 else {
            throw NSError(domain: "Bitwarden", code: Int(task.terminationStatus), userInfo: [NSLocalizedDescriptionKey: "Bitwarden command failed. Check your credentials, two-step code, and connection, then try again."])
        }
        return data
    }

    private static func runRBW(_ arguments: [String], allowFailure: Bool = false) throws -> (Int32, Data) {
        guard let path = cliPath("rbw") else {
            throw NSError(domain: "Bitwarden", code: 1, userInfo: [NSLocalizedDescriptionKey: "rbw was not found."])
        }
        let task = Process()
        task.executableURL = URL(fileURLWithPath: path)
        task.arguments = arguments
        var environment = ProcessInfo.processInfo.environment
        let searchPath = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]
        environment["PATH"] = ([environment["PATH"]].compactMap { $0 } + searchPath).joined(separator: ":")
        task.environment = environment
        task.standardInput = FileHandle.nullDevice
        let output = Pipe()
        task.standardOutput = output
        task.standardError = FileHandle.nullDevice
        try task.run()
        let timeout = DispatchWorkItem {
            if task.isRunning { task.terminate() }
        }
        DispatchQueue.global().asyncAfter(deadline: .now() + 120, execute: timeout)
        let data = output.fileHandleForReading.readDataToEndOfFile()
        task.waitUntilExit()
        timeout.cancel()
        guard task.terminationStatus == 0 || allowFailure else {
            throw NSError(domain: "Bitwarden", code: Int(task.terminationStatus), userInfo: [NSLocalizedDescriptionKey: "rbw could not complete the request. Check its account configuration and graphical pinentry, then try again."])
        }
        return (task.terminationStatus, data)
    }

    @MainActor func checkVault() async {
        guard vaultState != .working && vaultState != .checking else { return }
        vaultState = .checking
        vaultMessage = "Checking Bitwarden…"
        vaultItems = []
        do {
            usesRBW = Self.cliPath("rbw") != nil
            if usesRBW {
                let (result, _) = try await Task.detached { try Self.runRBW(["unlocked"], allowFailure: true) }.value
                if result == 0 {
                    await searchVault()
                } else {
                    let (_, config) = try await Task.detached { try Self.runRBW(["config", "show"]) }.value
                    let object = try JSONSerialization.jsonObject(with: config) as? [String: Any]
                    let configured = (object?["email"] as? String)?.isEmpty == false
                    vaultState = configured ? .locked : .loggedOut
                    vaultMessage = configured
                        ? "Unlock rbw using its configured pinentry prompt."
                        : "Enter your Bitwarden email to configure rbw, then sign in using its pinentry prompt."
                }
                return
            }
            let session = vaultSession
            let data = try await Task.detached { try Self.runBW(["status"], session: session) }.value
            guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let state = object["status"] as? String else {
                throw NSError(domain: "Bitwarden", code: 2, userInfo: [NSLocalizedDescriptionKey: "Bitwarden returned an invalid status."])
            }
            switch state {
            case "unlocked":
                await searchVault()
            case "locked":
                vaultState = .locked
                vaultMessage = "Enter your Bitwarden master password to unlock the vault."
            case "unauthenticated":
                vaultState = .loggedOut
                vaultMessage = "Sign in to Bitwarden to search your vault."
            default:
                vaultState = .idle
                vaultMessage = "Bitwarden returned an unknown status."
            }
        } catch {
            vaultState = .idle
            vaultMessage = error.localizedDescription
        }
    }

    @MainActor func unlockVault() async {
        let loggedOut = vaultState == .loggedOut
        let address = vaultEmail.trimmingCharacters(in: .whitespacesAndNewlines)
        if usesRBW {
            guard !loggedOut || !address.isEmpty else {
                vaultMessage = "Enter your Bitwarden email."
                return
            }
            vaultState = .working
            vaultMessage = "Waiting for the rbw pinentry prompt…"
            do {
                if loggedOut {
                    _ = try await Task.detached { try Self.runRBW(["config", "set", "email", address]) }.value
                }
                _ = try await Task.detached { try Self.runRBW(["login"]) }.value
                _ = try await Task.detached { try Self.runRBW(["unlock"]) }.value
                await searchVault()
            } catch {
                vaultState = loggedOut ? .loggedOut : .locked
                vaultMessage = error.localizedDescription
            }
            return
        }
        guard !vaultPassword.isEmpty, !loggedOut || !address.isEmpty else {
            vaultMessage = "Enter your Bitwarden email and master password."
            return
        }
        let secret = vaultPassword
        let code = vaultCode.trimmingCharacters(in: .whitespacesAndNewlines)
        let method = vaultMethod
        vaultPassword = ""
        vaultCode = ""
        vaultState = .working
        vaultMessage = loggedOut ? "Signing in to Bitwarden…" : "Unlocking Bitwarden…"
        do {
            var args = loggedOut ? ["login", address] : ["unlock"]
            args += ["--passwordenv", "LOWLAT_BW_PASSWORD", "--raw"]
            if loggedOut && !code.isEmpty { args += ["--method", method, "--code", code] }
            let command = args
            let data = try await Task.detached { try Self.runBW(command, password: secret) }.value
            guard let session = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines), !session.isEmpty else {
                throw NSError(domain: "Bitwarden", code: 3, userInfo: [NSLocalizedDescriptionKey: "Bitwarden did not return a vault session."])
            }
            vaultSession = session
            await searchVault()
        } catch {
            vaultState = loggedOut ? .loggedOut : .locked
            vaultMessage = error.localizedDescription
        }
    }

    @MainActor private func searchVault() async {
        vaultState = .working
        vaultMessage = "Searching for Parsec…"
        do {
            let session = vaultSession
            let rbw = usesRBW
            let data = try await Task.detached {
                if rbw { return try Self.runRBW(["search", "--raw", "Parsec"]).1 }
                return try Self.runBW(["list", "items", "--search", "Parsec"], session: session)
            }.value
            guard let items = try JSONSerialization.jsonObject(with: data) as? [[String: Any]] else {
                throw NSError(domain: "Bitwarden", code: 4, userInfo: [NSLocalizedDescriptionKey: "Bitwarden returned an invalid item list."])
            }
            vaultItems = items.compactMap { item in
                guard let id = item["id"] as? String else { return nil }
                let username: String?
                if rbw {
                    guard item["type"] as? String == "Login" else { return nil }
                    username = item["user"] as? String
                } else {
                    username = (item["login"] as? [String: Any])?["username"] as? String
                }
                guard let username, !username.isEmpty else { return nil }
                return VaultItem(id: id, name: item["name"] as? String ?? "Parsec", username: username)
            }
            vaultSelection = vaultItems.first?.id ?? ""
            vaultState = .choices
            vaultMessage = vaultItems.isEmpty ? "No Parsec login items found in Bitwarden." : "Choose a login to fill the sign-in form."
        } catch {
            vaultState = .idle
            vaultMessage = error.localizedDescription
        }
    }

    private static func vaultCode(id: String, rbw: Bool, session: String?) throws -> String {
        let data: Data
        if rbw {
            data = try runRBW(["code", id]).1
        } else {
            data = try runBW(["get", "totp", id, "--raw"], session: session)
        }
        guard let code = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines),
              !code.isEmpty, code.allSatisfy({ $0.isASCII && $0.isNumber }) else {
            throw NSError(domain: "Bitwarden", code: 6, userInfo: [NSLocalizedDescriptionKey: "Bitwarden did not return a valid two-factor code."])
        }
        return code
    }

    @MainActor func selectVaultItem() async {
        guard !vaultSelection.isEmpty else { return }
        let id = vaultSelection
        let session = vaultSession
        let rbw = usesRBW
        vaultState = .working
        do {
            let data = try await Task.detached {
                if rbw { return try Self.runRBW(["get", "--raw", id]).1 }
                return try Self.runBW(["get", "item", id], session: session)
            }.value
            guard let item = try JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let login = item[rbw ? "data" : "login"] as? [String: Any],
                  let username = login["username"] as? String, !username.isEmpty,
                  let secret = login["password"] as? String, !secret.isEmpty else {
                throw NSError(domain: "Bitwarden", code: 5, userInfo: [NSLocalizedDescriptionKey: "This item does not have both a username and password."])
            }
            // Discard any code left by a previously selected account.
            twoFactor = ""
            codeSource = nil
            let hasCode = (login["totp"] as? String)?.isEmpty == false
            var codeFailed = false
            if hasCode {
                do {
                    let code = try await Task.detached { try Self.vaultCode(id: id, rbw: rbw, session: session) }.value
                    twoFactor = code
                    codeSource = (id, rbw, session, code)
                } catch {
                    codeFailed = true
                }
            }
            email = username
            password = secret
            vaultSession = nil
            vaultItems = []
            vaultSelection = ""
            vaultState = .idle
            if codeFailed {
                vaultMessage = "Credentials filled, but Bitwarden could not generate a two-factor code. Enter it manually."
            } else if hasCode {
                vaultMessage = "Credentials and two-factor code filled."
            } else {
                vaultMessage = "Credentials filled. Enter a Parsec two-factor code if required."
            }
        } catch {
            vaultState = .choices
            vaultMessage = error.localizedDescription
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
                    HStack {
                        Button("Sign In") { Task { await host.signIn() } }
                            .disabled(host.authenticating || host.vaultState == .working || host.vaultState == .checking)
                        Button("Use Bitwarden…") { Task { await host.checkVault() } }
                            .disabled(host.authenticating || host.vaultState == .working || host.vaultState == .checking)
                    }
                    if host.vaultState == .loggedOut {
                        TextField("Bitwarden email", text: $host.vaultEmail)
                        if !host.usesRBW {
                            SecureField("Bitwarden master password", text: $host.vaultPassword)
                            SecureField("Bitwarden two-step code (optional)", text: $host.vaultCode)
                            Picker("Two-step method", selection: $host.vaultMethod) {
                                Text("Authenticator").tag("0")
                                Text("Email").tag("1")
                                Text("YubiKey OTP").tag("3")
                            }
                        }
                        Button("Sign In to Bitwarden") { Task { await host.unlockVault() } }
                    } else if host.vaultState == .locked {
                        if !host.usesRBW {
                            SecureField("Bitwarden master password", text: $host.vaultPassword)
                        }
                        Button("Unlock Bitwarden") { Task { await host.unlockVault() } }
                    } else if host.vaultState == .choices && !host.vaultItems.isEmpty {
                        Picker("Parsec login", selection: $host.vaultSelection) {
                            ForEach(host.vaultItems) { item in
                                Text("\(item.name) — \(item.username)").tag(item.id)
                            }
                        }
                        Button("Use Selected Login") { Task { await host.selectVaultItem() } }
                    }
                    if !host.vaultMessage.isEmpty {
                        Text(host.vaultMessage).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                    }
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
        }.formStyle(.grouped).frame(width: 480, height: 720)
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
