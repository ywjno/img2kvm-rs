# img2kvm-rs

A utility that convert disk image in Proxmox VE.

### Usage

The following command can conveniently convert an image file into the disk of a specified virtual machine in Proxmox VE.

```bash
$ img2kvm -f <IMG_FILE> --vm-id <VM_ID> -s <STORAGE>
```

At this point, the virtual machine will show an unused disk.

For more help, please run `img2kvm -h`.

### CLI examples

```bash
$ img2kvm -f openwrt-22.03.5-x86-64-generic-squashfs-combined-efi.img.gz --vm-id 100
```

The image file supports files ending with `iso`, `img`, `qcow2`, and `raw` (used as-is), and it also supports compressed files ending with `bz2`, `bzip2`, `gz`, `lzma`, `xz`, `zst`, and `zip` extensions.

### How to Build

Before executing the command `cargo build --release`, you need to install `liblzma` library.

- In windwos

  ```bash
  > vcpkg install liblzma:x64-windows-static-md
  ```

- In Linux like Ubuntu

  ```bash
  sudo apt-get install liblzma-dev
  ```
