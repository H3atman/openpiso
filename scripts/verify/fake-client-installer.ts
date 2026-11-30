// Writes a stand-in Client installer for client-update.sh: the smallest PE
// file whose .rsrc section holds the version resource string Tauri's NSIS
// template writes (`VIAddVersionKey "ProductVersion" "${VERSION}"`). It is not
// runnable; the Admin only reads its version and serves its bytes.
//
//   bun scripts/verify/fake-client-installer.ts <version> <out file>
const [version, outFile] = process.argv.slice(2);
if (!version || !outFile) {
  console.error("usage: fake-client-installer.ts <version> <out file>");
  process.exit(2);
}

const utf16 = (text: string) => Buffer.from(`${text}\0`, "utf16le");
// The String entry as it sits inside VS_VERSIONINFO: key, padding to 4 bytes, value.
const rsrc = Buffer.concat([
  Buffer.alloc(6),
  utf16("ProductVersion"),
  Buffer.alloc(2),
  utf16(version),
  Buffer.alloc(16),
]);

const peOffset = 0x40;
const rawOffset = 0x200;
const file = Buffer.alloc(rawOffset + rsrc.length);
file.write("MZ", 0, "latin1");
file.writeUInt32LE(peOffset, 0x3c);
file.write("PE\0\0", peOffset, "latin1");
file.writeUInt16LE(0x8664, peOffset + 4); // machine: x64
file.writeUInt16LE(1, peOffset + 6); // one section
file.writeUInt16LE(0, peOffset + 20); // no optional header
const section = peOffset + 24;
file.write(".rsrc", section, "latin1");
file.writeUInt32LE(rsrc.length, section + 16); // SizeOfRawData
file.writeUInt32LE(rawOffset, section + 20); // PointerToRawData
rsrc.copy(file, rawOffset);

await Bun.write(outFile, file);
