import Foundation

@main
struct FPUTil {
    static func main() {
        guard CommandLine.arguments.count == 3 else {
            fputs(usage(), stderr)
            exit(1)
        }

        let command = CommandLine.arguments[1]
        let path = CommandLine.arguments[2]

        guard FileManager.default.fileExists(atPath: path) else {
            fputs("ERROR: File not found: \(path)\n", stderr)
            exit(1)
        }

        switch command {
        case "materialize":
            materialize(path: path)
        case "evict":
            evict(path: path)
        case "status":
            status(path: path)
        default:
            fputs("ERROR: Unknown command '\(command)'\n\(usage())", stderr)
            exit(1)
        }
    }

    // MARK: - materialize

    static func materialize(path: String) {
        let result = runWithTimeout("/bin/cat", args: [path], timeout: 120)
        switch result {
        case .success:
            print("materialized")
        case .timeout:
            fputs("ERROR: materialize timed out (120s) — provider may be unresponsive\n", stderr)
            exit(1)
        case .failure(let status):
            fputs("ERROR: materialize failed with status \(status)\n", stderr)
            exit(1)
        }
    }

    // MARK: - evict

    static func evict(path: String) {
        let result = runWithTimeout("/usr/bin/brctl", args: ["evict", path], timeout: 60)
        switch result {
        case .success:
            print("evicted")
        case .timeout:
            fputs("ERROR: evict timed out\n", stderr)
            exit(1)
        case .failure(let status):
            fputs("ERROR: brctl evict failed with status \(status)\n", stderr)
            fputs("NOTE: brctl evict is broken on macOS 26 beta. Use Finder → 'Remove Download' instead.\n", stderr)
            exit(1)
        }
    }

    // MARK: - status

    static func status(path: String) {
        let xattrResult = run("/usr/bin/xattr", args: ["-l", path])
        let hasDatalessXattr = xattrResult.output.contains("com.apple.fileprovider.dataless_item")

        if hasDatalessXattr {
            print("dataless")
        } else {
            let url = URL(fileURLWithPath: path)
            if let values = try? url.resourceValues(forKeys: [.fileSizeKey]) {
                print("materialized (\(formatSize(values.fileSize ?? 0)))")
            } else {
                print("materialized")
            }
        }
    }

    // MARK: - helpers

    enum RunResult {
        case success
        case timeout
        case failure(Int32)
    }

    static func run(_ exec: String, args: [String]) -> (exitCode: Int32, output: String) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: exec)
        process.arguments = args

        let outPipe = Pipe()
        process.standardOutput = outPipe
        process.standardError = outPipe

        do {
            try process.run()
            process.waitUntilExit()
        } catch {
            return (-1, error.localizedDescription)
        }

        let data = outPipe.fileHandleForReading.readDataToEndOfFile()
        let output = String(data: data, encoding: .utf8) ?? ""
        return (process.terminationStatus, output)
    }

    static func runWithTimeout(_ exec: String, args: [String], timeout: Int) -> RunResult {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: exec)
        process.arguments = args
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice

        do {
            try process.run()
        } catch {
            return .failure(-1)
        }

        let deadline = Date().addingTimeInterval(TimeInterval(timeout))
        while process.isRunning {
            if Date() > deadline {
                process.terminate()
                return .timeout
            }
            Thread.sleep(forTimeInterval: 0.1)
        }

        return process.terminationStatus == 0 ? .success : .failure(process.terminationStatus)
    }

    static func formatSize(_ bytes: Int) -> String {
        if bytes < 1024 { return "\(bytes)B" }
        if bytes < 1048576 { return "\(bytes / 1024)KB" }
        if bytes < 1073741824 { return "\(bytes / 1048576)MB" }
        return String(format: "%.1fGB", Double(bytes) / 1073741824)
    }

    static func usage() -> String {
        """
        fputil — File Provider CLI utility

        Usage:
          fputil materialize <path>    Force download file from cloud provider
          fputil evict <path>          Remove local copy, keep in cloud (uses brctl)
          fputil status <path>         Show file state (materialized|dataless)

        """
    }
}
