// Loads metallibs with the real Metal framework, builds their pipelines and
// runs them, so banane's output can be checked against Apple's compiler on
// a Mac (or, built for iOS, on a device).
//
//   swift check.swift banane.metallib [reference.metallib]
//
// It knows the test shaders under crates/msl/tests: CocoaSpice's
// vertexShader/samplingShader, and probe_vs/probe_fs/probe_k. With a
// reference library it compares the rendered and computed bytes.

import Foundation
import Metal

let dev = MTLCreateSystemDefaultDevice()!
let queue = dev.makeCommandQueue()!

func bytes(_ t: MTLTexture, _ bpp: Int) -> [UInt8] {
    var out = [UInt8](repeating: 0, count: t.width * t.height * bpp)
    t.getBytes(&out, bytesPerRow: t.width * bpp, from: MTLRegionMake2D(0, 0, t.width, t.height), mipmapLevel: 0)
    return out
}

func texture(_ f: MTLPixelFormat, _ w: Int, _ h: Int, _ usage: MTLTextureUsage, fill bpp: Int = 0) -> MTLTexture {
    let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: f, width: w, height: h, mipmapped: false)
    d.usage = usage
    d.storageMode = .shared
    let t = dev.makeTexture(descriptor: d)!
    if bpp > 0 {
        var data = [UInt8](repeating: 0, count: w * h * bpp)
        if f == .rgba32Float {
            data.withUnsafeMutableBytes { p in
                let fl = p.bindMemory(to: Float.self)
                for i in 0..<fl.count { fl[i] = Float(i % 7) / 7 }
            }
        } else {
            for i in 0..<data.count { data[i] = UInt8((i * 37) & 0xff) }
        }
        if f == .rgba16Float {
            data.withUnsafeMutableBytes { p in
                let h = p.bindMemory(to: UInt16.self)
                for i in 0..<h.count { h[i] = 0x3800 + UInt16(i % 5) * 0x100 } // 0.5 ... ~1.5
            }
        }
        t.replace(region: MTLRegionMake2D(0, 0, w, h), mipmapLevel: 0, withBytes: data, bytesPerRow: w * bpp)
    }
    return t
}

func buffer<T>(_ v: [T]) -> MTLBuffer {
    v.withUnsafeBytes { dev.makeBuffer(bytes: $0.baseAddress!, length: max($0.count, 16), options: .storageModeShared)! }
}

let identity: [Float] = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]

func sampler() -> MTLSamplerState {
    let d = MTLSamplerDescriptor()
    d.minFilter = .linear
    d.magFilter = .linear
    return dev.makeSamplerState(descriptor: d)!
}

/// Runs whatever test shaders `lib` has; returns their output bytes.
func run(_ lib: MTLLibrary) throws -> [String: [UInt8]] {
    var out: [String: [UInt8]] = [:]
    let names = Set(lib.functionNames)
    for n in lib.functionNames.sorted() {
        let f = lib.makeFunction(name: n)!
        print("  \(n): \(f.functionType == .vertex ? "vertex" : f.functionType == .fragment ? "fragment" : "kernel")")
    }
    if names.contains("vertexShader") && names.contains("samplingShader") {
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = lib.makeFunction(name: "vertexShader")
        d.fragmentFunction = lib.makeFunction(name: "samplingShader")
        d.colorAttachments[0].pixelFormat = .rgba16Float
        let p = try dev.makeRenderPipelineState(descriptor: d)
        print("  render pipeline vertexShader+samplingShader: ok")
        for inverted in [false, true] {
            let target = texture(.rgba16Float, 16, 16, [.renderTarget, .shaderRead])
            let rp = MTLRenderPassDescriptor()
            rp.colorAttachments[0].texture = target
            rp.colorAttachments[0].loadAction = .clear
            rp.colorAttachments[0].storeAction = .store
            let cb = queue.makeCommandBuffer()!
            let e = cb.makeRenderCommandEncoder(descriptor: rp)!
            e.setRenderPipelineState(p)
            let verts: [Float] = [-8, -8, 0, 1, 8, -8, 1, 1, -8, 8, 0, 0, 8, 8, 1, 0]
            e.setVertexBuffer(buffer(verts), offset: 0, index: 0)
            e.setVertexBuffer(buffer([UInt32(16), UInt32(16)]), offset: 0, index: 1)
            e.setVertexBuffer(buffer(identity), offset: 0, index: 2)
            e.setVertexBuffer(buffer([UInt8(inverted ? 0 : 1)]), offset: 0, index: 3)
            e.setFragmentTexture(texture(.rgba8Unorm, 4, 4, [.shaderRead], fill: 4), index: 0)
            e.setFragmentSamplerState(sampler(), index: 0)
            e.setFragmentBuffer(buffer([UInt8(inverted ? 1 : 0)]), offset: 0, index: 0)
            e.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
            e.endEncoding()
            cb.commit()
            cb.waitUntilCompleted()
            if let err = cb.error { throw err }
            out["cocoaspice inverted=\(inverted)"] = bytes(target, 8)
        }
    }
    if names.contains("probe_vs") && names.contains("probe_fs") {
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = lib.makeFunction(name: "probe_vs")
        d.fragmentFunction = lib.makeFunction(name: "probe_fs")
        let vd = MTLVertexDescriptor()
        vd.attributes[0].format = .float2
        vd.attributes[0].offset = 0
        vd.attributes[0].bufferIndex = 0
        vd.attributes[1].format = .float4
        vd.attributes[1].offset = 16
        vd.attributes[1].bufferIndex = 0
        vd.layouts[0].stride = 32
        d.vertexDescriptor = vd
        d.colorAttachments[0].pixelFormat = .rgba32Float
        d.colorAttachments[1].pixelFormat = .rgba16Float
        d.depthAttachmentPixelFormat = .depth32Float
        let p = try dev.makeRenderPipelineState(descriptor: d)
        print("  render pipeline probe_vs+probe_fs: ok")
        let c0 = texture(.rgba32Float, 16, 16, [.renderTarget])
        let c1 = texture(.rgba16Float, 16, 16, [.renderTarget])
        let depth = texture(.depth32Float, 16, 16, [.renderTarget])
        let rp = MTLRenderPassDescriptor()
        rp.colorAttachments[0].texture = c0
        rp.colorAttachments[1].texture = c1
        for i in 0..<2 {
            rp.colorAttachments[i].loadAction = .clear
            rp.colorAttachments[i].storeAction = .store
        }
        rp.depthAttachment.texture = depth
        rp.depthAttachment.loadAction = .clear
        rp.depthAttachment.storeAction = .store
        let ds = MTLDepthStencilDescriptor()
        ds.depthCompareFunction = .always
        ds.isDepthWriteEnabled = true
        let cb = queue.makeCommandBuffer()!
        let e = cb.makeRenderCommandEncoder(descriptor: rp)!
        e.setRenderPipelineState(p)
        e.setDepthStencilState(dev.makeDepthStencilState(descriptor: ds))
        // VIn { float2 p (padded to 16); float4 c }
        let v: [Float] = [-1, -1, 0, 0, 1, 0, 0, 1,
                          1, -1, 0, 0, 0, 1, 0, 1,
                          -1, 1, 0, 0, 0, 0, 1, 1,
                          1, 1, 0, 0, 1, 1, 1, 1]
        e.setVertexBuffer(buffer(v), offset: 0, index: 0)
        e.setVertexBuffer(buffer(identity), offset: 0, index: 1)
        e.setVertexBuffer(buffer([Float](repeating: 0.01, count: 8)), offset: 0, index: 2)
        e.setFragmentTexture(texture(.rgba32Float, 4, 4, [.shaderRead], fill: 16), index: 0)
        e.setFragmentTexture(texture(.rgba16Float, 16, 16, [.shaderRead], fill: 8), index: 1)
        e.setFragmentSamplerState(sampler(), index: 0)
        e.setFragmentBuffer(buffer([UInt32(3)]), offset: 0, index: 0)
        e.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        e.endEncoding()
        cb.commit()
        cb.waitUntilCompleted()
        if let err = cb.error { throw err }
        out["probe c0"] = bytes(c0, 16)
        out["probe c1"] = bytes(c1, 8)
    }
    if names.contains("probe_k") {
        let p = try dev.makeComputePipelineState(function: lib.makeFunction(name: "probe_k")!)
        print("  compute pipeline probe_k: ok")
        let a = texture(.rgba32Float, 8, 8, [.shaderRead], fill: 16)
        let b = texture(.rgba32Float, 8, 8, [.shaderWrite])
        let cnt = buffer([UInt32(0)])
        let cb = queue.makeCommandBuffer()!
        let e = cb.makeComputeCommandEncoder()!
        e.setComputePipelineState(p)
        e.setTexture(a, index: 0)
        e.setTexture(b, index: 1)
        e.setBuffer(cnt, offset: 0, index: 0)
        e.setThreadgroupMemoryLength(64 * 4, index: 0)
        e.dispatchThreads(MTLSize(width: 8, height: 8, depth: 1), threadsPerThreadgroup: MTLSize(width: 8, height: 8, depth: 1))
        e.endEncoding()
        cb.commit()
        cb.waitUntilCompleted()
        if let err = cb.error { throw err }
        out["probe_k b"] = bytes(b, 16)
        out["probe_k cnt"] = Array(UnsafeRawBufferPointer(start: cnt.contents(), count: 4))
    }
    return out
}

var results: [[String: [UInt8]]] = []
var failed = false
for path in CommandLine.arguments.dropFirst() {
    print(path)
    do {
        let lib = try dev.makeLibrary(URL: URL(fileURLWithPath: path))
        results.append(try run(lib))
    } catch {
        print("  FAILED: \(error)")
        failed = true
    }
}
if results.count == 2 {
    for (k, v) in results[0].sorted(by: { $0.key < $1.key }) {
        guard let r = results[1][k] else { print("\(k): reference has no result"); continue }
        let diff = zip(v, r).filter { $0 != $1 }.count
        print("\(k): \(diff == 0 ? "identical" : "\(diff) of \(v.count) bytes differ")")
        if diff != 0 { failed = true }
    }
}
exit(failed ? 1 : 0)
