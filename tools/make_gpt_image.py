#!/usr/bin/env python3
"""Assemble a GPT disk image from filesystem images.

Usage: make_gpt_image.py OUTPUT ESP_IMAGE DATA_IMAGE...

The first partition is the EFI System Partition (ESP_IMAGE); each DATA_IMAGE
becomes a Linux filesystem data partition, in order. Every partition starts
on a 1 MiB boundary. Zero-filled 1 MiB blocks are skipped, so OUTPUT stays
sparse.

Reference: UEFI Specification 2.10, §5.2.3 (protective MBR) and §5.3 (GPT).
"""
import os
import struct
import sys
import uuid
import zlib

SECTOR = 512
ALIGNMENT_SECTORS = 2048  # 1 MiB
ENTRY_COUNT = 128
ENTRY_SIZE = 128
ENTRY_ARRAY_SECTORS = ENTRY_COUNT * ENTRY_SIZE // SECTOR  # 32
ESP_TYPE = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B")
LINUX_DATA_TYPE = uuid.UUID("0FC63DAF-8483-4772-8E79-3D69D8477DE4")
COPY_CHUNK = 1 << 20


def align_up(value, alignment):
    return (value + alignment - 1) // alignment * alignment


def protective_mbr(total_sectors):
    entry = struct.pack(
        "<B3sB3sII",
        0x00,                               # not bootable
        b"\x00\x02\x00",                    # CHS of LBA 1
        0xEE,                               # GPT protective
        b"\xff\xff\xff",                    # CHS not representable
        1,
        min(total_sectors - 1, 0xFFFFFFFF),
    )
    return bytes(446) + entry + bytes(48) + b"\x55\xaa"


def gpt_header(my_lba, alternate_lba, last_usable, disk_guid, entries_lba, entries_crc):
    def pack(header_crc):
        return struct.pack(
            "<8sIIIIQQQQ16sQIII",
            b"EFI PART", 0x00010000, 92, header_crc, 0,
            my_lba, alternate_lba, 2 + ENTRY_ARRAY_SECTORS, last_usable,
            disk_guid.bytes_le, entries_lba, ENTRY_COUNT, ENTRY_SIZE, entries_crc,
        )
    return pack(zlib.crc32(pack(0))).ljust(SECTOR, b"\x00")


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    output, images = sys.argv[1], sys.argv[2:]

    layout = []  # (type guid, name, path, first lba, last lba)
    next_lba = ALIGNMENT_SECTORS
    for index, path in enumerate(images):
        sectors = align_up(os.path.getsize(path), SECTOR) // SECTOR
        partition_type = ESP_TYPE if index == 0 else LINUX_DATA_TYPE
        name = "EFI system partition" if index == 0 else os.path.basename(path)
        layout.append((partition_type, name, path, next_lba, next_lba + sectors - 1))
        next_lba = align_up(next_lba + sectors, ALIGNMENT_SECTORS)
    total_sectors = next_lba + 1 + ENTRY_ARRAY_SECTORS
    backup_entries_lba = total_sectors - 1 - ENTRY_ARRAY_SECTORS

    entries = b"".join(
        struct.pack("<16s16sQQQ72s", partition_type.bytes_le, uuid.uuid4().bytes_le,
                    first, last, 0, name.encode("utf-16-le"))
        for partition_type, name, _, first, last in layout
    ).ljust(ENTRY_COUNT * ENTRY_SIZE, b"\x00")
    entries_crc = zlib.crc32(entries)
    disk_guid = uuid.uuid4()

    with open(output, "wb") as disk:
        disk.truncate(total_sectors * SECTOR)
        disk.write(protective_mbr(total_sectors))
        disk.write(gpt_header(1, total_sectors - 1, backup_entries_lba - 1, disk_guid, 2, entries_crc))
        disk.write(entries)
        for _, _, path, first, _ in layout:
            disk.seek(first * SECTOR)
            with open(path, "rb") as image:
                while chunk := image.read(COPY_CHUNK):
                    if chunk.count(0) == len(chunk):
                        disk.seek(len(chunk), os.SEEK_CUR)
                    else:
                        disk.write(chunk)
        disk.seek(backup_entries_lba * SECTOR)
        disk.write(entries)
        disk.write(gpt_header(total_sectors - 1, 1, backup_entries_lba - 1, disk_guid,
                              backup_entries_lba, entries_crc))


if __name__ == "__main__":
    main()
