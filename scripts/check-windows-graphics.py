"""List DXGI adapters and test D3D11 creation without opening a window or capturing.

Use the decimal HighPart,LowPart pair with NOISE_TEST_DXGI_LUID for an
isolated headless browser run. Adapter IDs are only valid for this boot.
"""

import ctypes as c
import sys
from uuid import UUID


class Description(c.Structure):
    """DXGI_ADAPTER_DESC1, including the per-boot LUID."""

    _fields_ = [
        ("name", c.c_wchar * 128),
        ("vendor", c.c_uint),
        ("device", c.c_uint),
        ("subsystem", c.c_uint),
        ("revision", c.c_uint),
        ("video", c.c_size_t),
        ("system", c.c_size_t),
        ("shared", c.c_size_t),
        ("low", c.c_uint32),
        ("high", c.c_int32),
        ("flags", c.c_uint),
    ]


def method(obj, slot, *args):
    table = c.cast(obj, c.POINTER(c.POINTER(c.c_void_p))).contents
    return c.WINFUNCTYPE(c.c_int32, c.c_void_p, *args)(table[slot])


def release(obj):
    if obj:
        method(obj, 2)(obj)  # IUnknown::Release


def main():
    if sys.platform != "win32":
        raise SystemExit("Requires Windows")
    ptr = c.c_void_p
    factory = ptr()
    iid = UUID("770aae78-f26f-4dba-a829-253c83d1b387").bytes_le  # IDXGIFactory1
    c.OleDLL("dxgi").CreateDXGIFactory1(iid, c.byref(factory))
    try:
        create = c.WinDLL("d3d11").D3D11CreateDevice
        create.argtypes = [
            ptr, c.c_uint, ptr, c.c_uint, ptr, c.c_uint, c.c_uint,
            c.POINTER(ptr), c.POINTER(c.c_uint), c.POINTER(ptr),
        ]
        enumerate_adapter = method(factory, 12, c.c_uint, c.POINTER(ptr))
        index = 0
        while True:
            adapter = ptr()
            status = enumerate_adapter(factory, index, c.byref(adapter)) & 0xFFFFFFFF
            if status == 0x887A0002:  # DXGI_ERROR_NOT_FOUND
                break
            if status:
                raise OSError(f"EnumAdapters1 failed at {index} (0x{status:08X})")
            index += 1
            device, context = ptr(), ptr()
            try:
                desc = Description()
                hr = method(adapter, 10, c.POINTER(Description))(adapter, c.byref(desc))
                if hr:
                    raise OSError(f"GetDesc1 failed (0x{hr & 0xFFFFFFFF:08X})")
                # D3D_DRIVER_TYPE_UNKNOWN for an explicit adapter, BGRA as in WGC.
                hr = create(adapter, 0, None, 0x20, None, 0, 7,
                            c.byref(device), None, c.byref(context))
                result = "OK" if hr == 0 else f"0x{hr & 0xFFFFFFFF:08X}"
                print(f"{desc.high},{desc.low}\tD3D11 {result}\t{desc.name}")
            finally:
                release(context)
                release(device)
                release(adapter)
    finally:
        release(factory)


if __name__ == "__main__":
    main()
