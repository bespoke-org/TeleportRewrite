import Foundation

struct Metadata: Decodable {
    struct Package: Decodable {
        let id, name, version, manifestPath: String
        let source, license: String?
    }
    struct Graph: Decodable {
        struct Node: Decodable {
            struct Dependency: Decodable {
                struct Kind: Decodable { let kind: String? }
                let pkg: String
                let depKinds: [Kind]
            }
            let id: String
            let deps: [Dependency]
        }
        let nodes: [Node]
    }
    let packages: [Package]
    let resolve: Graph
}

let decoder = JSONDecoder()
decoder.keyDecodingStrategy = .convertFromSnakeCase
let metadata = try decoder.decode(
    Metadata.self, from: FileHandle.standardInput.readDataToEndOfFile())

// Cargo's null dependency kind means a normal dependency. Skip build tools and test fixtures.
let nodes = Dictionary(uniqueKeysWithValues: metadata.resolve.nodes.map { ($0.id, $0.deps) })
var pending = metadata.packages.filter { ["tp-daemon", "tp-cli", "tp-helperd"].contains($0.name) }
    .map(\.id)
var included = Set<String>()
while let id = pending.popLast() {
    guard included.insert(id).inserted else { continue }
    for dep in nodes[id, default: []] where dep.depKinds.contains(where: { $0.kind == nil }) {
        pending.append(dep.pkg)
    }
}

let packages = metadata.packages.filter { $0.source != nil && included.contains($0.id) }
let prefixes = ["license", "licence", "notice", "copying", "copyright", "unlicense"]
for package in packages.sorted(by: { ($0.name, $0.version) < ($1.name, $1.version) }) {
    let dir = URL(fileURLWithPath: package.manifestPath).deletingLastPathComponent()
    var files: [String] = []
    // Some packages include separate notices for vendored code and data.
    guard let entries = FileManager.default.enumerator(atPath: dir.path) else {
        throw CocoaError(.fileReadUnknown)
    }
    for case let path as String in entries {
        let name = (path as NSString).lastPathComponent.lowercased()
        if prefixes.contains(where: name.hasPrefix),
            entries.fileAttributes?[.type] as? FileAttributeType == .typeRegular
        {
            files.append(path)
        }
    }
    guard !files.isEmpty else {
        FileHandle.standardError.write(
            Data("Missing license files for \(package.name) \(package.version)\n".utf8))
        exit(1)
    }
    print("## \(package.name) \(package.version) (\(package.license ?? "see below"))")
    for file in files.sorted() {
        print("\n\(file)\n")
        print(try String(contentsOf: dir.appendingPathComponent(file), encoding: .utf8))
    }
}
