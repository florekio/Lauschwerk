// lauschwerk-capture: captures the audio of one application (or the whole system)
// plus the microphone, as two separate 16 kHz mono float32 streams.
//
//   lauschwerk-capture permission
//   lauschwerk-capture list
//   lauschwerk-capture capture (--pid N | --bundle ID | --system) [--no-mic] [--mic-device ID]
//                        [--wav-dir DIR --seconds S] [--exit-on-stdin-close]
//   lauschwerk-capture probe --file PATH                  (prints the duration of a sound or video file)
//   lauschwerk-capture decode --file PATH                 (streams a file's audio as 'A' frames)
//
// Without --wav-dir, audio is written to stdout as frames:
//   tag u8 ('A' = app audio, 'M' = microphone) | pts f64 LE (seconds) | count u32 LE | count * f32 LE
// Status and errors are JSON lines on stderr.

import AVFoundation
import AppKit
import CoreGraphics
import CoreMedia
import Foundation
import ScreenCaptureKit

let targetSampleRate = 16000.0
let targetFormat = AVAudioFormat(
    commonFormat: .pcmFormatFloat32, sampleRate: targetSampleRate, channels: 1, interleaved: false)!

// MARK: - Output helpers

func emit(_ object: [String: Any]) {
    guard var data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    else { return }
    data.append(0x0A)
    FileHandle.standardError.write(data)
}

func fail(_ message: String, code: Int32 = 1) -> Never {
    emit(["event": "error", "message": message])
    exit(code)
}

func printJSON(_ object: Any) {
    guard let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
    else { return }
    FileHandle.standardOutput.write(data)
    FileHandle.standardOutput.write(Data([0x0A]))
}

/// Writes one audio frame to stdout in the format described at the top of this file.
func writeFrame(tag: UInt8, pts: Double, samples: [Float]) {
    var frame = Data(capacity: 13 + samples.count * 4)
    frame.append(tag)
    withUnsafeBytes(of: pts.bitPattern.littleEndian) { frame.append(contentsOf: $0) }
    withUnsafeBytes(of: UInt32(samples.count).littleEndian) { frame.append(contentsOf: $0) }
    samples.withUnsafeBufferPointer { frame.append(Data(buffer: $0)) }
    let written = frame.withUnsafeBytes { fwrite($0.baseAddress, 1, $0.count, stdout) }
    if written != frame.count { exit(0) }  // parent went away
    fflush(stdout)
}

func writeWav(_ samples: [Float], to url: URL) throws {
    let dataBytes = UInt32(samples.count * 4)
    var header = Data()
    func u32(_ v: UInt32) { withUnsafeBytes(of: v.littleEndian) { header.append(contentsOf: $0) } }
    func u16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { header.append(contentsOf: $0) } }
    header.append(contentsOf: Array("RIFF".utf8)); u32(36 + dataBytes)
    header.append(contentsOf: Array("WAVE".utf8))
    header.append(contentsOf: Array("fmt ".utf8)); u32(16)
    u16(3)  // IEEE float
    u16(1)  // mono
    u32(UInt32(targetSampleRate)); u32(UInt32(targetSampleRate) * 4)
    u16(4); u16(32)
    header.append(contentsOf: Array("data".utf8)); u32(dataBytes)
    var out = header
    samples.withUnsafeBufferPointer { out.append(Data(buffer: $0)) }
    try out.write(to: url)
}

func rms(_ samples: [Float]) -> Double {
    guard !samples.isEmpty else { return 0 }
    var sum = 0.0
    for s in samples { sum += Double(s) * Double(s) }
    return (sum / Double(samples.count)).squareRoot()
}

// MARK: - Resampling

/// Converts whatever format ScreenCaptureKit hands us into 16 kHz mono float32.
final class Resampler {
    private var converter: AVAudioConverter?
    private var inputFormat: AVAudioFormat?

    func convert(_ sampleBuffer: CMSampleBuffer) -> [Float] {
        guard let description = CMSampleBufferGetFormatDescription(sampleBuffer) else { return [] }
        let format = AVAudioFormat(cmAudioFormatDescription: description)
        let frames = AVAudioFrameCount(CMSampleBufferGetNumSamples(sampleBuffer))
        guard frames > 0, let input = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames)
        else { return [] }
        input.frameLength = frames
        guard
            CMSampleBufferCopyPCMDataIntoAudioBufferList(
                sampleBuffer, at: 0, frameCount: Int32(frames), into: input.mutableAudioBufferList)
                == noErr
        else { return [] }

        if converter == nil || inputFormat != format {
            converter = AVAudioConverter(from: format, to: targetFormat)
            inputFormat = format
        }
        guard let converter else { return [] }

        let capacity = AVAudioFrameCount(Double(frames) * targetSampleRate / format.sampleRate) + 64
        guard let output = AVAudioPCMBuffer(pcmFormat: targetFormat, frameCapacity: capacity)
        else { return [] }

        var fed = false
        var error: NSError?
        let status = converter.convert(to: output, error: &error) { _, outStatus in
            if fed {
                outStatus.pointee = .noDataNow
                return nil
            }
            fed = true
            outStatus.pointee = .haveData
            return input
        }
        guard status != .error, let channels = output.floatChannelData else { return [] }
        return Array(UnsafeBufferPointer(start: channels[0], count: Int(output.frameLength)))
    }
}

// MARK: - Capture

final class Capturer: NSObject, SCStreamOutput, SCStreamDelegate, AVCaptureAudioDataOutputSampleBufferDelegate {
    let collect: Bool
    var appSamples: [Float] = []
    var micSamples: [Float] = []
    private let appResampler = Resampler()
    private let micResampler = Resampler()
    var micClock: CMClock?

    init(collect: Bool) { self.collect = collect }

    func stream(
        _ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of type: SCStreamOutputType
    ) {
        guard sampleBuffer.isValid else { return }
        if type == .audio {
            let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer).seconds
            handle(sampleBuffer, tag: 0x41, pts: pts, resampler: appResampler)
        }
    }

    // Microphone, from the separate AVCaptureSession.
    func captureOutput(
        _ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        guard sampleBuffer.isValid else { return }
        // Put the timestamp on the host clock, which is what ScreenCaptureKit uses.
        var time = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        if let clock = micClock {
            time = CMSyncConvertTime(time, from: clock, to: CMClockGetHostTimeClock())
        }
        handle(sampleBuffer, tag: 0x4D, pts: time.seconds, resampler: micResampler)
    }

    var onStreamError: ((Error) -> Void)?

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        onStreamError?(error)
    }

    private func handle(_ sampleBuffer: CMSampleBuffer, tag: UInt8, pts: Double, resampler: Resampler) {
        let samples = resampler.convert(sampleBuffer)
        guard !samples.isEmpty else { return }
        if collect {
            if tag == 0x41 { appSamples.append(contentsOf: samples) } else { micSamples.append(contentsOf: samples) }
            return
        }
        writeFrame(tag: tag, pts: pts, samples: samples)
    }
}

// MARK: - Arguments

let arguments = Array(CommandLine.arguments.dropFirst())
func option(_ name: String) -> String? {
    guard let index = arguments.firstIndex(of: name), index + 1 < arguments.count else { return nil }
    return arguments[index + 1]
}
func flag(_ name: String) -> Bool { arguments.contains(name) }

func shareableContent() async -> SCShareableContent {
    do {
        return try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
    } catch {
        fail("cannot read shareable content (screen recording permission missing?): \(error.localizedDescription)", code: 3)
    }
}

// MARK: - Audio files

/// Opens the audio of a sound or video file. Returns the tracks and the duration in seconds.
func openAudioFile() async -> (AVURLAsset, [AVAssetTrack], Double) {
    guard let path = option("--file") else { fail("missing --file PATH") }
    guard FileManager.default.isReadableFile(atPath: path) else { fail("the file cannot be read") }
    let asset = AVURLAsset(url: URL(fileURLWithPath: path))
    do {
        let tracks = try await asset.loadTracks(withMediaType: .audio)
        guard !tracks.isEmpty else { fail("this file contains no audio that macOS can read") }
        // The audio's own length: a video's picture track can run longer.
        var seconds = 0.0
        for track in tracks {
            let end = try await track.load(.timeRange).end.seconds
            if end.isFinite { seconds = max(seconds, end) }
        }
        // Some containers (Ogg) open fine but report nothing that can be decoded.
        guard seconds > 0 else { fail("this file contains no audio that macOS can read") }
        return (asset, tracks, seconds)
    } catch {
        fail("this file is not an audio format macOS can read")
    }
}

signal(SIGPIPE, SIG_IGN)

// Top-level code would pick the completion-handler overloads of the SCStream calls.
func run() async {
    switch arguments.first {
    case "permission":
        let request = flag("--request")
        let screen = request ? CGRequestScreenCaptureAccess() : CGPreflightScreenCaptureAccess()
        var mic = AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
        if request && !mic { mic = await AVCaptureDevice.requestAccess(for: .audio) }
        printJSON(["screenRecording": screen, "microphone": mic])

    case "list":
        // Deliberately not SCShareableContent: querying it from a second process
        // interrupts a capture that is already running.
        let own = ProcessInfo.processInfo.processIdentifier
        let apps = NSWorkspace.shared.runningApplications
            .filter { $0.activationPolicy == .regular && $0.processIdentifier != own && !($0.localizedName ?? "").isEmpty }
            .sorted { $0.localizedName!.localizedCaseInsensitiveCompare($1.localizedName!) == .orderedAscending }
            .map { ["pid": Int($0.processIdentifier), "name": $0.localizedName!, "bundleId": $0.bundleIdentifier ?? ""] as [String: Any] }
        printJSON(apps)

    case "capture":
        let content = await shareableContent()
        guard let display = content.displays.first else { fail("no display found") }

        let filter: SCContentFilter
        if flag("--system") {
            // List every application explicitly. The "exclude nothing" form of the
            // filter was observed to deliver silence for audio that the per-app
            // form captures fine.
            let own = ProcessInfo.processInfo.processIdentifier
            let everything = content.applications.filter { $0.processID != own }
            filter = SCContentFilter(display: display, including: everything, exceptingWindows: [])
        } else {
            let app: SCRunningApplication?
            if let pidText = option("--pid"), let pid = Int32(pidText) {
                app = content.applications.first { $0.processID == pid }
            } else if let bundle = option("--bundle") {
                app = content.applications.first { $0.bundleIdentifier == bundle }
            } else {
                fail("capture needs --pid, --bundle or --system")
            }
            guard let app else { fail("application not found") }
            filter = SCContentFilter(display: display, including: [app], exceptingWindows: [])
        }

        let wantMic = !flag("--no-mic")
        let config = SCStreamConfiguration()
        config.capturesAudio = true
        config.sampleRate = 48000
        config.channelCount = 1
        config.excludesCurrentProcessAudio = true
        // Video is mandatory for an SCStream; keep it as cheap as possible.
        config.width = 2
        config.height = 2
        config.minimumFrameInterval = CMTime(value: 1, timescale: 1)
        config.showsCursor = false

        let wavDir = option("--wav-dir")
        let capturer = Capturer(collect: wavDir != nil)
        let queue = DispatchQueue(label: "lauschwerk.capture.audio")
        // The microphone runs on its own capture session rather than through
        // ScreenCaptureKit's captureMicrophone, so a problem with one stream
        // cannot take the other down.
        let micSession = AVCaptureSession()
        if wantMic {
            let device: AVCaptureDevice?
            if let id = option("--mic-device") { device = AVCaptureDevice(uniqueID: id) } else { device = AVCaptureDevice.default(for: .audio) }
            guard let device, let input = try? AVCaptureDeviceInput(device: device), micSession.canAddInput(input)
            else { fail("could not open the microphone", code: 3) }
            micSession.addInput(input)
            let output = AVCaptureAudioDataOutput()
            output.setSampleBufferDelegate(capturer, queue: queue)
            guard micSession.canAddOutput(output) else { fail("could not read from the microphone", code: 3) }
            micSession.addOutput(output)
            micSession.startRunning()
            queue.sync { capturer.micClock = micSession.synchronizationClock }
        }
        // macOS interrupts a stream when another process uses ScreenCaptureKit
        // (a screenshot tool, a screen share). Start a fresh one instead of
        // losing the rest of the meeting.
        final class StreamBox { var stream: SCStream?; var restarts: [Date] = [] }
        let box = StreamBox()
        @Sendable func startStream() async throws {
            let stream = SCStream(filter: filter, configuration: config, delegate: capturer)
            try stream.addStreamOutput(capturer, type: .audio, sampleHandlerQueue: queue)
            try await stream.startCapture()
            box.stream = stream
        }
        capturer.onStreamError = { error in
            if (error as NSError).code == SCStreamError.Code.userStopped.rawValue {
                fail("capture was stopped from the macOS menu bar", code: 2)
            }
            Task { @MainActor in
                let now = Date()
                box.restarts = box.restarts.filter { now.timeIntervalSince($0) < 60 } + [now]
                if box.restarts.count > 5 { fail("stream stopped: \(error.localizedDescription)", code: 2) }
                for attempt in 1...5 {
                    try? await Task.sleep(nanoseconds: 300_000_000 * UInt64(attempt))
                    do {
                        try await startStream()
                        emit(["event": "restarted", "reason": error.localizedDescription])
                        return
                    } catch {}
                }
                fail("stream stopped and could not be restarted: \(error.localizedDescription)", code: 2)
            }
        }
        do {
            try await startStream()
        } catch {
            fail("could not start capture: \(error.localizedDescription)", code: 3)
        }

        emit(["event": "started", "sampleRate": Int(targetSampleRate), "microphone": wantMic])

        let stopSignal = AsyncStream<Void> { continuation in
            for sig in [SIGINT, SIGTERM] {
                signal(sig, SIG_IGN)
                let source = DispatchSource.makeSignalSource(signal: sig, queue: .global())
                source.setEventHandler { continuation.yield() }
                source.resume()
                continuation.onTermination = { _ in source.cancel() }
            }
            if flag("--exit-on-stdin-close") {
                Thread.detachNewThread {
                    var byte: UInt8 = 0
                    while read(STDIN_FILENO, &byte, 1) > 0 {}
                    continuation.yield()
                }
            }
            if let seconds = option("--seconds").flatMap(Double.init) {
                DispatchQueue.global().asyncAfter(deadline: .now() + seconds) { continuation.yield() }
            }
        }
        for await _ in stopSignal { break }

        micSession.stopRunning()
        capturer.onStreamError = nil
        try? await box.stream?.stopCapture()
        queue.sync {}
        if let wavDir {
            let dir = URL(fileURLWithPath: wavDir, isDirectory: true)
            do {
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                try writeWav(capturer.appSamples, to: dir.appendingPathComponent("app.wav"))
                if wantMic { try writeWav(capturer.micSamples, to: dir.appendingPathComponent("mic.wav")) }
            } catch {
                fail("could not write wav: \(error.localizedDescription)")
            }
            emit([
                "event": "stopped",
                "appSeconds": Double(capturer.appSamples.count) / targetSampleRate,
                "appRms": rms(capturer.appSamples),
                "micSeconds": Double(capturer.micSamples.count) / targetSampleRate,
                "micRms": rms(capturer.micSamples),
            ])
        } else {
            emit(["event": "stopped"])
        }

    case "probe":
        let (_, _, seconds) = await openAudioFile()
        printJSON(["seconds": seconds])

    case "decode":
        let (asset, tracks, seconds) = await openAudioFile()
        if flag("--exit-on-stdin-close") {
            Thread.detachNewThread {
                var byte: UInt8 = 0
                while read(STDIN_FILENO, &byte, 1) > 0 {}
                exit(0)
            }
        }
        // The reader decodes, mixes all audio tracks down and resamples in one go.
        let output = AVAssetReaderAudioMixOutput(audioTracks: tracks, audioSettings: [
            AVFormatIDKey: kAudioFormatLinearPCM,
            AVSampleRateKey: targetSampleRate,
            AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 32,
            AVLinearPCMIsFloatKey: true,
            AVLinearPCMIsBigEndianKey: false,
            AVLinearPCMIsNonInterleaved: false,
        ])
        guard let reader = try? AVAssetReader(asset: asset), reader.canAdd(output) else { fail("cannot decode this file") }
        reader.add(output)
        guard reader.startReading() else { fail("cannot decode this file: \(reader.error?.localizedDescription ?? "unknown error")") }
        emit(["event": "started", "sampleRate": Int(targetSampleRate), "seconds": seconds])

        var written = 0
        while let buffer = output.copyNextSampleBuffer() {
            guard let block = CMSampleBufferGetDataBuffer(buffer) else { continue }
            var samples = [Float](repeating: 0, count: CMBlockBufferGetDataLength(block) / MemoryLayout<Float>.size)
            guard !samples.isEmpty else { continue }
            let status = samples.withUnsafeMutableBytes {
                CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: $0.count, destination: $0.baseAddress!)
            }
            guard status == kCMBlockBufferNoErr else { fail("cannot decode this file") }
            writeFrame(tag: 0x41, pts: Double(written) / targetSampleRate, samples: samples)
            written += samples.count
        }
        if reader.status == .failed {
            fail("decoding stopped early: \(reader.error?.localizedDescription ?? "unknown error")")
        }
        emit(["event": "stopped", "seconds": Double(written) / targetSampleRate])

    default:
        fail("usage: lauschwerk-capture permission [--request] | list | probe --file PATH | decode --file PATH [--exit-on-stdin-close] | capture (--pid N | --bundle ID | --system) [--no-mic] [--mic-device ID] [--wav-dir DIR --seconds S] [--exit-on-stdin-close]")
    }
}

await run()
