import Darwin
import Foundation

struct DecisionDiagnostics: Encodable {
	struct Score: Encodable {
		let ngram: Float
		let total: Float
		let frequency: UInt32
		let rarePair: Bool
	}

	let verdict: String
	let confidence: Float
	let coreLength: Int
	let current: Score?
	let target: Score?
}

struct LearningWord: Encodable {
	let id = UUID()
	let asTyped: String
	let us: String
	let ukrainianPc: String
	let layoutAsTyped: SupportedLayout
	let appBundleId: String
	let diagnostics: DecisionDiagnostics
}

struct LearningEvent: Encodable {
	enum Kind: String, Codable {
		case autoConverted = "auto_converted"
		case falsePositive = "false_positive"
		case miss
		case convertedLate = "converted_late"
		case retro
		case leftAlone = "left_alone"
	}

	let timestamp = Date()
	let kind: Kind
	let word: LearningWord
	let layoutBefore: SupportedLayout
	let layoutAfter: SupportedLayout
	var rewriteId: UUID?
	var wordsUntilSwitch: Int?
	var spanLength: Int?
}

/// The event tap enqueues individual decisions. The file queue owns rotation and clearing.
final class LearningLog {
	private let queue = DispatchQueue(label: "mova.learning-log")
	private let pending = DispatchSemaphore(value: 64)
	private let directory: URL
	private let fileLimit: Int

	private var current: URL { directory.appendingPathComponent("learning-log.jsonl") }
	private var previous: URL { directory.appendingPathComponent("learning-log.previous.jsonl") }

	init(
		directory: URL = FileManager.default.homeDirectoryForCurrentUser
			.appendingPathComponent("Library/Application Support/MovaSwitch", isDirectory: true),
		fileLimit: Int = 1_048_576
	) {
		self.directory = directory
		self.fileLimit = fileLimit
	}

	func record(_ event: LearningEvent) {
		guard pending.wait(timeout: .now()) == .success else { return }
		queue.async {
			defer { self.pending.signal() }
			do {
				try self.append(event)
			} catch {
				// No typed text or file contents go to the system log, even on errors.
				return
			}
		}
	}

	func clear() throws {
		try queue.sync {
			try removeIfPresent(current)
			try removeIfPresent(previous)
		}
	}

	func flush() {
		queue.sync {}
	}

	private func append(_ event: LearningEvent) throws {
		let encoder = JSONEncoder()
		encoder.keyEncodingStrategy = .convertToSnakeCase
		encoder.dateEncodingStrategy = .iso8601
		var line = try encoder.encode(event)
		line.append(0x0a)
		guard line.count <= fileLimit else { return }
		try FileManager.default.createDirectory(
			at: directory, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700]
		)

		let (file, size) = try openLog()
		if size <= fileLimit - line.count {
			defer { try? file.close() }
			try file.write(contentsOf: line)
			return
		}

		try file.close()
		try removeIfPresent(previous)
		try FileManager.default.moveItem(at: current, to: previous)
		let (newFile, _) = try openLog()
		defer { try? newFile.close() }
		try newFile.write(contentsOf: line)
	}

	private func openLog() throws -> (FileHandle, Int) {
		let descriptor = current.withUnsafeFileSystemRepresentation { path -> Int32 in
			guard let path else { return -1 }
			return Darwin.open(path, O_WRONLY | O_APPEND | O_CREAT | O_NOFOLLOW | O_NONBLOCK, 0o600)
		}
		guard descriptor >= 0 else { throw CocoaError(.fileWriteUnknown) }
		let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
		var info = stat()
		guard fstat(descriptor, &info) == 0,
			  (info.st_mode & mode_t(S_IFMT)) == mode_t(S_IFREG),
			  info.st_nlink == 1,
			  fchmod(descriptor, 0o600) == 0 else {
			throw CocoaError(.fileWriteUnknown)
		}
		return (handle, Int(info.st_size))
	}

	private func removeIfPresent(_ url: URL) throws {
		do {
			try FileManager.default.removeItem(at: url)
		} catch let error as CocoaError where error.code == .fileNoSuchFile || error.code == .fileReadNoSuchFile {
			return
		}
	}
}
