#!/usr/bin/env python3
"""Build a bootable BarOS image for VirtualBox (and other UEFI machines).

Usage: python tools/mkimage.py <baros.efi> <output.iso|output.vhd>

The output format follows the extension:

.iso  UEFI-bootable CD image (El Torito, no-emulation):
  sectors 0..15   ISO 9660 system area (empty)
  16 / 17 / 18    primary volume descriptor / El Torito boot record / terminator
  19..22          path tables, root directory, boot catalog
  23              BIOS hint: a 16-bit program that only prints "enable EFI"
  24..            8 MiB FAT16 image holding EFI/BOOT/BOOTX64.EFI (also visible
                  as EFIBOOT.IMG in the ISO root)
  BarOS itself is UEFI-only. The boot catalog has a BIOS default entry (the
  hint) and an EFI section (the real boot), the usual hybrid layout, so a VM
  left in BIOS mode explains itself instead of "No bootable medium found".

.vhd  fixed-size hard-disk image (34 MiB + 512-byte footer):
  LBA 0            protective MBR
  LBA 1..33        primary GPT header + 128 partition entries
  LBA 2048..67583  EFI System Partition, FAT16, holding EFI/BOOT/BOOTX64.EFI
  last 33 LBAs     backup GPT entries + header

Only the given output *file* is written; this never touches a physical disk.
The image is built in memory, read back and checked, and only then written.
Standard library only (Python 3.8+). Output is byte-for-byte reproducible.
"""

import struct
import sys
import uuid
import zlib
from pathlib import Path

SECTOR = 512
PART_START = 2048                 # 1 MiB alignment
PART_SECTORS = 32 * 1024 * 1024 // SECTOR
DISK_SECTORS = PART_START + PART_SECTORS + 2048
GPT_ENTRIES = 128
GPT_ENTRY_SIZE = 128
GPT_ENTRY_SECTORS = GPT_ENTRIES * GPT_ENTRY_SIZE // SECTOR  # 32

ESP_TYPE = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B")
# Fixed (uuid5) identifiers keep the image reproducible.
DISK_GUID = uuid.uuid5(uuid.NAMESPACE_URL, "baros:disk")
PART_GUID = uuid.uuid5(uuid.NAMESPACE_URL, "baros:esp")
VHD_UUID = uuid.uuid5(uuid.NAMESPACE_URL, "baros:vhd")

# FAT16 volumes: the VHD's 32 MiB ESP uses 2 KiB clusters; the ISO's 8 MiB
# boot image uses 512-byte clusters to stay above FAT16's 4085-cluster minimum.
# The ISO image must also stay below 65536 sectors: El Torito stores its
# size in a 16-bit field.
VHD_CLUSTER_SECTORS = 4
ISO_ESP_SECTORS = 8 * 1024 * 1024 // SECTOR
ISO_CLUSTER_SECTORS = 1
RESERVED_SECTORS = 1
NUM_FATS = 2
ROOT_ENTRIES = 512
ROOT_DIR_SECTORS = ROOT_ENTRIES * 32 // SECTOR
FAT_DATE = ((2026 - 1980) << 9) | (1 << 5) | 1  # 2026-01-01, fixed for reproducibility
ATTR_DIR, ATTR_FILE = 0x10, 0x20
EOC = 0xFFFF

ISO_SECTOR = 2048
ISO_DATE = b"2026010100000000\x00"  # fixed for reproducibility

BIOS_HINT = (b"BarOS needs UEFI firmware, but this machine booted in legacy BIOS mode.\r\n"
             b"In VirtualBox: power off the VM, open Settings > System > Motherboard,\r\n"
             b"tick 'Enable EFI', then start the VM again.\r\n")

# 16-bit real-mode program the BIOS loads at 0000:7C00 (or 07C0:0000; it
# only uses DS-relative and relative addressing, so either works). It prints
# the NUL-terminated message after the code via INT 10h teletype, then halts.
BIOS_CODE = bytes([
    0xFA,              # 00 cli
    0x31, 0xC0,        # 01 xor ax, ax
    0x8E, 0xD8,        # 03 mov ds, ax
    0x8E, 0xD0,        # 05 mov ss, ax
    0xBC, 0x00, 0x7C,  # 07 mov sp, 0x7C00
    0xFB,              # 0A sti
    0xFC,              # 0B cld
    0xBE, 0x20, 0x7C,  # 0C mov si, 0x7C20      ; message, right after the code
    0xAC,              # 0F next: lodsb
    0x84, 0xC0,        # 10 test al, al
    0x74, 0x09,        # 12 jz done (0x1D)
    0xB4, 0x0E,        # 14 mov ah, 0x0E        ; teletype output
    0xBB, 0x07, 0x00,  # 16 mov bx, 0x0007      ; page 0, light grey
    0xCD, 0x10,        # 19 int 0x10
    0xEB, 0xF2,        # 1B jmp next (0x0F)
    0xF4,              # 1D done: hlt
    0xEB, 0xFD,        # 1E jmp done (0x1D)
])
assert len(BIOS_CODE) == 0x20, "message address in BIOS_CODE assumes 32 code bytes"


class ImageError(Exception):
    pass


def check_efi(data: bytes) -> None:
    """Reject anything that is not an x86_64 PE32+ EFI application."""
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise ImageError("input is not a PE file (no MZ header)")
    pe = struct.unpack_from("<I", data, 0x3C)[0]
    if pe + 24 + 70 > len(data) or data[pe:pe + 4] != b"PE\0\0":
        raise ImageError("input has no valid PE header")
    machine = struct.unpack_from("<H", data, pe + 4)[0]
    magic, = struct.unpack_from("<H", data, pe + 24)
    subsystem, = struct.unpack_from("<H", data, pe + 24 + 68)
    if machine != 0x8664 or magic != 0x20B:
        raise ImageError("input is not an x86_64 PE32+ image")
    if subsystem != 10:
        raise ImageError(f"input subsystem is {subsystem}, expected 10 (EFI application)")


# ---------------------------------------------------------------- FAT16

def fat_geometry(sectors: int, spc: int):
    """(sectors per FAT, first data sector, cluster count) for a FAT16 volume."""
    fat = 1
    while True:
        clusters = (sectors - RESERVED_SECTORS - NUM_FATS * fat - ROOT_DIR_SECTORS) // spc
        if (clusters + 2) * 2 <= fat * SECTOR:
            break
        fat += 1
    if not 4085 <= clusters <= 65524:
        raise ImageError(f"{sectors} sectors / {spc} per cluster is not a valid FAT16 volume")
    return fat, RESERVED_SECTORS + NUM_FATS * fat + ROOT_DIR_SECTORS, clusters


def dir_entry(name: bytes, attr: int, cluster: int, size: int) -> bytes:
    assert len(name) == 11
    return struct.pack("<11sBBBHHHHHHHI", name, attr, 0, 0, 0, FAT_DATE, FAT_DATE,
                       0, 0, FAT_DATE, cluster, size)


def build_fat16(efi: bytes, sectors: int, spc: int, hidden: int) -> bytes:
    """FAT16 volume of `sectors` holding /EFI/BOOT/BOOTX64.EFI. `hidden` is
    the volume's starting LBA on its disk (0 when it is not in a partition)."""
    fat_sectors, data_start, cluster_count = fat_geometry(sectors, spc)
    vol = bytearray(sectors * SECTOR)
    cluster_bytes = spc * SECTOR
    file_clusters = max(1, -(-len(efi) // cluster_bytes))
    if 4 + file_clusters > cluster_count + 2:
        raise ImageError("EFI file does not fit in the FAT volume")

    # Boot sector / BPB. Use the 16-bit total only when it fits.
    small, large = (sectors, 0) if sectors < 0x10000 else (0, sectors)
    struct.pack_into("<3s8sHBHBHHBHHHII", vol, 0, b"\xEB\x3C\x90", b"BAROS   ",
                     SECTOR, spc, RESERVED_SECTORS, NUM_FATS, ROOT_ENTRIES, small,
                     0xF8, fat_sectors, 63, 255, hidden, large)
    struct.pack_into("<BBBI11s8s", vol, 36, 0x80, 0, 0x29, 0xBA205000,
                     b"BAROS      ", b"FAT16   ")
    vol[510:512] = b"\x55\xAA"

    # Cluster plan: 2 = /EFI, 3 = /EFI/BOOT, 4.. = BOOTX64.EFI (contiguous).
    fat = [0] * (cluster_count + 2)
    fat[0], fat[1] = 0xFFF8, 0xFFFF
    fat[2] = fat[3] = EOC
    for c in range(4, 4 + file_clusters):
        fat[c] = c + 1
    fat[4 + file_clusters - 1] = EOC
    fat_bytes = struct.pack(f"<{len(fat)}H", *fat)
    for i in range(NUM_FATS):
        off = (RESERVED_SECTORS + i * fat_sectors) * SECTOR
        vol[off:off + len(fat_bytes)] = fat_bytes

    root = (RESERVED_SECTORS + NUM_FATS * fat_sectors) * SECTOR
    vol[root:root + 32] = dir_entry(b"BAROS      ", 0x08, 0, 0)  # volume label
    vol[root + 32:root + 64] = dir_entry(b"EFI        ", ATTR_DIR, 2, 0)

    def cluster_off(c: int) -> int:
        return (data_start + (c - 2) * spc) * SECTOR

    efi_dir = cluster_off(2)
    vol[efi_dir:efi_dir + 96] = (dir_entry(b".          ", ATTR_DIR, 2, 0)
                                 + dir_entry(b"..         ", ATTR_DIR, 0, 0)
                                 + dir_entry(b"BOOT       ", ATTR_DIR, 3, 0))
    boot_dir = cluster_off(3)
    vol[boot_dir:boot_dir + 96] = (dir_entry(b".          ", ATTR_DIR, 3, 0)
                                   + dir_entry(b"..         ", ATTR_DIR, 2, 0)
                                   + dir_entry(b"BOOTX64 EFI", ATTR_FILE, 4, len(efi)))
    data = cluster_off(4)
    vol[data:data + len(efi)] = efi
    return bytes(vol)


# ---------------------------------------------------------------- GPT + VHD

def gpt_header(current: int, backup: int, entries_lba: int, entries_crc: int) -> bytes:
    hdr = bytearray(struct.pack("<8sIIIIQQQQ16sQIII", b"EFI PART", 0x00010000, 92, 0, 0,
                                current, backup, 34, DISK_SECTORS - 34,
                                DISK_GUID.bytes_le, entries_lba, GPT_ENTRIES,
                                GPT_ENTRY_SIZE, entries_crc))
    struct.pack_into("<I", hdr, 16, zlib.crc32(hdr))
    return bytes(hdr) + bytes(SECTOR - len(hdr))


def vhd_geometry(total_sectors: int):
    """CHS geometry per the Microsoft VHD specification, appendix."""
    ts = min(total_sectors, 65535 * 16 * 255)
    if ts >= 65535 * 16 * 63:
        spt, heads = 255, 16
        cth = ts // spt
    else:
        spt = 17
        cth = ts // spt
        heads = max(4, (cth + 1023) // 1024)
        if cth >= heads * 1024 or heads > 16:
            spt, heads = 31, 16
            cth = ts // spt
        if cth >= heads * 1024:
            spt, heads = 63, 16
            cth = ts // spt
    return cth // heads, heads, spt


def vhd_footer(size: int) -> bytes:
    cyl, heads, spt = vhd_geometry(size // SECTOR)
    footer = bytearray(struct.pack(">8sIIQI4sI4sQQHBBII16sB", b"conectix", 2, 0x00010000,
                                   0xFFFFFFFFFFFFFFFF, 0, b"bros", 0x00010000, b"Wi2k",
                                   size, size, cyl, heads, spt, 2, 0, VHD_UUID.bytes, 0))
    footer += bytes(SECTOR - len(footer))
    struct.pack_into(">I", footer, 64, ~sum(footer) & 0xFFFFFFFF)
    return bytes(footer)


def build_vhd(efi: bytes) -> bytes:
    disk = bytearray(DISK_SECTORS * SECTOR)

    # Protective MBR: one 0xEE partition covering the disk (UEFI spec 5.2.3).
    struct.pack_into("<B3sB3sII", disk, 446, 0, b"\x00\x02\x00", 0xEE, b"\xFF\xFF\xFF",
                     1, min(DISK_SECTORS - 1, 0xFFFFFFFF))
    disk[510:512] = b"\x55\xAA"

    entries = bytearray(GPT_ENTRIES * GPT_ENTRY_SIZE)
    name = "EFI System Partition".encode("utf-16-le")
    struct.pack_into("<16s16sQQQ72s", entries, 0, ESP_TYPE.bytes_le, PART_GUID.bytes_le,
                     PART_START, PART_START + PART_SECTORS - 1, 0, name)
    entries_crc = zlib.crc32(entries)

    last = DISK_SECTORS - 1
    backup_entries = last - GPT_ENTRY_SECTORS
    disk[SECTOR:2 * SECTOR] = gpt_header(1, last, 2, entries_crc)
    disk[2 * SECTOR:2 * SECTOR + len(entries)] = entries
    disk[backup_entries * SECTOR:backup_entries * SECTOR + len(entries)] = entries
    disk[last * SECTOR:] = gpt_header(last, 1, backup_entries, entries_crc)

    esp = build_fat16(efi, PART_SECTORS, VHD_CLUSTER_SECTORS, PART_START)
    disk[PART_START * SECTOR:(PART_START + PART_SECTORS) * SECTOR] = esp
    return bytes(disk) + vhd_footer(len(disk))


# ---------------------------------------------------------------- ISO 9660 + El Torito

def both16(v: int) -> bytes:
    return struct.pack("<H", v) + struct.pack(">H", v)


def both32(v: int) -> bytes:
    return struct.pack("<I", v) + struct.pack(">I", v)


def iso_dir_record(name: bytes, lba: int, size: int, is_dir: bool) -> bytes:
    rec = (struct.pack("<BB", 0, 0) + both32(lba) + both32(size)
           + bytes([126, 1, 1, 0, 0, 0, 0])  # 2026-01-01 00:00:00 UTC
           + bytes([2 if is_dir else 0, 0, 0]) + both16(1) + bytes([len(name)]) + name)
    rec += b"\0" * (len(rec) % 2)  # records are padded to even length
    return bytes([len(rec)]) + rec[1:]


def build_iso(efi: bytes) -> bytes:
    esp = build_fat16(efi, ISO_ESP_SECTORS, ISO_CLUSTER_SECTORS, 0)
    esp_sectors = len(esp) // ISO_SECTOR
    L_PATH, M_PATH, ROOT, CATALOG, BIOS, ESP = 19, 20, 21, 22, 23, 24
    total = ESP + esp_sectors
    iso = bytearray(total * ISO_SECTOR)

    def put(sector: int, data: bytes):
        iso[sector * ISO_SECTOR:sector * ISO_SECTOR + len(data)] = data

    root_record = iso_dir_record(b"\0", ROOT, ISO_SECTOR, True)
    pvd = bytearray(ISO_SECTOR)
    pvd[0:8] = b"\x01CD001\x01\x00"
    pvd[8:40] = b" " * 32                                   # system id
    pvd[40:72] = b"BAROS".ljust(32)                          # volume id
    pvd[80:88] = both32(total)
    pvd[120:124] = both16(1)                                 # volume set size
    pvd[124:128] = both16(1)                                 # volume sequence number
    pvd[128:132] = both16(ISO_SECTOR)
    pvd[132:140] = both32(10)                                # path table size
    struct.pack_into("<I", pvd, 140, L_PATH)
    struct.pack_into(">I", pvd, 148, M_PATH)
    pvd[156:156 + 34] = root_record
    pvd[190:813] = b" " * (813 - 190)                        # set/publisher/preparer/app ids, files
    for off in (813, 830, 847, 864):                         # created/modified/expires/effective
        pvd[off:off + 17] = ISO_DATE if off != 847 else b"0" * 16 + b"\0"
    pvd[881] = 1                                             # file structure version
    put(16, pvd)

    boot_record = bytearray(ISO_SECTOR)
    boot_record[0:7] = b"\x00CD001\x01"
    boot_record[7:39] = b"EL TORITO SPECIFICATION".ljust(32, b"\0")
    struct.pack_into("<I", boot_record, 0x47, CATALOG)
    put(17, boot_record)
    put(18, b"\xFFCD001\x01")                                # terminator

    put(L_PATH, struct.pack("<BBIH", 1, 0, ROOT, 1) + b"\0\0")
    put(M_PATH, struct.pack(">BBIH", 1, 0, ROOT, 1) + b"\0\0")

    put(ROOT, root_record + iso_dir_record(b"\x01", ROOT, ISO_SECTOR, True)
        + iso_dir_record(b"BOOT.CAT;1", CATALOG, ISO_SECTOR, False)
        + iso_dir_record(b"EFIBOOT.IMG;1", ESP, len(esp), False))

    # Boot catalog (El Torito 1.0): validation entry (platform 0 = x86 BIOS),
    # default entry = BIOS hint, then a final section header for platform
    # 0xEF (EFI) with one entry = the FAT image. No emulation; counts are in
    # 512-byte units and must fit 16 bits.
    validation = bytearray(struct.pack("<BBH24sHBB", 1, 0, 0, b"BarOS".ljust(24, b"\0"), 0, 0x55, 0xAA))
    struct.pack_into("<H", validation, 28, (-sum(struct.unpack("<16H", validation))) & 0xFFFF)
    bios_entry = struct.pack("<BBHBBHI20s", 0x88, 0, 0, 0, 0, ISO_SECTOR // SECTOR, BIOS, b"")
    efi_header = struct.pack("<BBH28s", 0x91, 0xEF, 1, b"")
    efi_entry = struct.pack("<BBHBBHI20s", 0x88, 0, 0, 0, 0, len(esp) // SECTOR, ESP, b"")
    put(CATALOG, bytes(validation) + bios_entry + efi_header + efi_entry)

    put(BIOS, BIOS_CODE + BIOS_HINT + b"\0")
    put(ESP, esp)
    return bytes(iso)


# ---------------------------------------------------------------- read-back checks

def fail(msg):
    raise ImageError("self-check failed: " + msg)


def verify_fat(vol: bytes, efi: bytes) -> None:
    """Walk /EFI/BOOT/BOOTX64.EFI the way firmware would and compare it to `efi`."""
    bps, spc, rsv, nfats, nroot = struct.unpack_from("<HBHBH", vol, 11)
    fatsz = struct.unpack_from("<H", vol, 22)[0]
    if bps != SECTOR or spc == 0 or vol[54:62] != b"FAT16   " or vol[510:512] != b"\x55\xAA":
        fail("FAT16 boot sector")
    root_off = (rsv + nfats * fatsz) * bps
    data_start = rsv + nfats * fatsz + nroot * 32 // bps

    def chain(c):
        seen = set()
        while 2 <= c < 0xFFF8:
            if c in seen:
                fail("FAT cluster loop")
            seen.add(c)
            off = (data_start + (c - 2) * spc) * bps
            yield vol[off:off + spc * bps]
            c = struct.unpack_from("<H", vol, rsv * bps + 2 * c)[0]

    def find(dir_bytes, name):
        for i in range(0, len(dir_bytes), 32):
            if dir_bytes[i:i + 11] == name:
                return struct.unpack_from("<HI", dir_bytes, i + 26)
        fail(f"{name!r} not found")

    efi_c, _ = find(vol[root_off:root_off + nroot * 32], b"EFI        ")
    boot_c, _ = find(b"".join(chain(efi_c)), b"BOOT       ")
    file_c, size = find(b"".join(chain(boot_c)), b"BOOTX64 EFI")
    if b"".join(chain(file_c))[:size] != efi or size != len(efi):
        fail("BOOTX64.EFI contents differ from input")


def verify_vhd(image: bytes, efi: bytes) -> None:
    raw, footer = image[:-SECTOR], bytearray(image[-SECTOR:])
    stored = struct.unpack_from(">I", footer, 64)[0]
    struct.pack_into(">I", footer, 64, 0)
    if footer[:8] != b"conectix" or stored != ~sum(footer) & 0xFFFFFFFF:
        fail("VHD footer")
    if struct.unpack_from(">Q", footer, 48)[0] != len(raw) or raw[510:512] != b"\x55\xAA" or raw[450] != 0xEE:
        fail("VHD size or protective MBR")

    for lba in (1, len(raw) // SECTOR - 1):
        hdr = bytearray(raw[lba * SECTOR:lba * SECTOR + 92])
        crc = struct.unpack_from("<I", hdr, 16)[0]
        struct.pack_into("<I", hdr, 16, 0)
        if hdr[:8] != b"EFI PART" or zlib.crc32(hdr) != crc:
            fail(f"GPT header at LBA {lba}")
        entries_lba, count, size, entries_crc = struct.unpack_from("<QIII", hdr, 72)
        entries = raw[entries_lba * SECTOR:entries_lba * SECTOR + count * size]
        if zlib.crc32(entries) != entries_crc:
            fail(f"GPT entries for header at LBA {lba}")
    if entries[:16] != ESP_TYPE.bytes_le:
        fail("first partition is not an EFI System Partition")
    first, last_lba = struct.unpack_from("<QQ", entries, 32)
    verify_fat(raw[first * SECTOR:(last_lba + 1) * SECTOR], efi)


def verify_iso(image: bytes, efi: bytes) -> None:
    pvd = image[16 * ISO_SECTOR:17 * ISO_SECTOR]
    if pvd[:6] != b"\x01CD001" or struct.unpack_from("<I", pvd, 80)[0] * ISO_SECTOR != len(image):
        fail("ISO primary volume descriptor")
    brvd = image[17 * ISO_SECTOR:18 * ISO_SECTOR]
    if brvd[:7] != b"\x00CD001\x01" or not brvd[7:39].startswith(b"EL TORITO SPECIFICATION"):
        fail("El Torito boot record")
    catalog_lba = struct.unpack_from("<I", brvd, 0x47)[0]
    cat = image[catalog_lba * ISO_SECTOR:catalog_lba * ISO_SECTOR + 128]
    if cat[0] != 1 or cat[30:32] != b"\x55\xAA" or sum(struct.unpack("<16H", cat[:32])) & 0xFFFF:
        fail("boot catalog validation entry")

    def entry(offset):
        indicator, media, _, _, _, count, lba = struct.unpack_from("<BBHBBHI", cat, offset)
        if indicator != 0x88 or media != 0:
            fail(f"boot catalog entry at {offset} is not bootable no-emulation")
        return image[lba * ISO_SECTOR:lba * ISO_SECTOR + count * SECTOR]

    if not entry(32).startswith(BIOS_CODE + BIOS_HINT + b"\0"):
        fail("BIOS default entry does not hold the hint program")
    if cat[64] != 0x91 or cat[65] != 0xEF or struct.unpack_from("<H", cat, 66)[0] != 1:
        fail("boot catalog has no final EFI section header")
    verify_fat(entry(96), efi)


BUILDERS = {".iso": (build_iso, verify_iso), ".vhd": (build_vhd, verify_vhd)}


def main(argv) -> int:
    if len(argv) != 3:
        print(__doc__.split("\n\n")[1], file=sys.stderr)
        return 2
    src, dst = Path(argv[1]), Path(argv[2])
    if dst.suffix.lower() not in BUILDERS:
        print("error: output must be a .iso or .vhd file", file=sys.stderr)
        return 2
    build, verify = BUILDERS[dst.suffix.lower()]
    try:
        efi = src.read_bytes()
        check_efi(efi)
        image = build(efi)
        verify(image, efi)
    except (OSError, ImageError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_bytes(image)
    print(f"wrote {dst} ({len(image)} bytes, BOOTX64.EFI {len(efi)} bytes, self-check passed)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
