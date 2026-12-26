//! `axutils` 4.0 堆分配预算回归测试（合并原 `convert_alloc` 与 `crypto_aes_alloc`）。
//!
//! 使用线程局部计数器统计当前线程的精确堆分配次数与大缓冲分配次数，避免并行测试线程
//! 干扰，确保 `itoa`/`zmij`/`uuid`/`hex` 与预展开 `AesCipher` 的分配预算不回退。

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    hint::black_box,
};

#[cfg(feature = "aes")]
const PAYLOAD_LEN: usize = 128 * 1024;

thread_local! {
    /// 当前线程累计堆分配/扩容次数。
    static THREAD_ALLOCS: Cell<usize> = const { Cell::new(0) };
    /// 当前线程累计大缓冲（`>= PAYLOAD_LEN`）分配/扩容次数。
    static THREAD_LARGE_ALLOCS: Cell<usize> = const { Cell::new(0) };
}

/// 线程局部计数全局分配器包装。
struct ThreadCountingAllocator;

#[global_allocator]
static ALLOCATOR: ThreadCountingAllocator = ThreadCountingAllocator;

#[inline]
fn record_alloc(size: usize) {
    let _ = THREAD_ALLOCS.try_with(|c| c.set(c.get() + 1));
    #[cfg(feature = "aes")]
    if size >= PAYLOAD_LEN {
        let _ = THREAD_LARGE_ALLOCS.try_with(|c| c.set(c.get() + 1));
    }
    #[cfg(not(feature = "aes"))]
    let _ = size;
}

unsafe impl GlobalAlloc for ThreadCountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_alloc(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record_alloc(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// 统计当前线程执行 `op` 期间发生的精确堆分配次数。
fn count_allocations<F: FnOnce()>(op: F) -> usize {
    THREAD_ALLOCS.with(|c| c.set(0));
    op();
    THREAD_ALLOCS.with(Cell::get)
}

#[test]
fn codec_stack_buffers_and_hex_stay_within_allocation_budget() {
    use axutils::codec::hex;

    // 默认零依赖 hex::encode_lower 仅做 1 次精确分配。
    let input = [0xab_u8; 64];
    let hex_allocs = count_allocations(|| {
        let encoded = hex::encode_lower(input).unwrap();
        black_box(encoded);
    });
    assert_eq!(hex_allocs, 1, "hex::encode_lower 应精确分配 1 次结果缓冲区");

    #[cfg(feature = "codec-int")]
    {
        use axutils::codec::int::{self, IntegerBuffer};

        let mut buffer = IntegerBuffer::new();
        let _ = int::integer_to_str(i64::MIN, &mut buffer);
        assert_eq!(
            count_allocations(|| {
                black_box(int::integer_to_str(i64::MAX, &mut buffer));
            }),
            0
        );

        let mut output = String::with_capacity(64);
        int::append_integer(&mut output, 1_i128);
        output.clear();
        assert_eq!(
            count_allocations(|| {
                int::append_integer(&mut output, i128::MIN);
                black_box(&output);
            }),
            0
        );
    }

    #[cfg(feature = "codec-float")]
    {
        use axutils::codec::float::{self, FloatBuffer};

        let mut buffer = FloatBuffer::default();
        let _ = float::float_to_str(1.25_f64, &mut buffer);
        assert_eq!(
            count_allocations(|| {
                black_box(float::float_to_str(-1.25_f64, &mut buffer));
            }),
            0
        );

        let mut output = String::with_capacity(64);
        float::append_float(&mut output, 1.25_f64);
        output.clear();
        assert_eq!(
            count_allocations(|| {
                float::append_float(&mut output, -1.25_f64);
                black_box(&output);
            }),
            0
        );
    }

    #[cfg(feature = "codec-uuid")]
    {
        use axutils::codec::uuid::{self, UuidBuffer};

        let id = uuid::string_to_uuid("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let mut buffer = UuidBuffer::new();
        let _ = uuid::uuid_to_str(&id, &mut buffer);
        assert_eq!(
            count_allocations(|| {
                black_box(uuid::uuid_to_str(&id, &mut buffer));
            }),
            0
        );

        let mut output = String::with_capacity(64);
        uuid::append_uuid(&mut output, &id);
        output.clear();
        assert_eq!(
            count_allocations(|| {
                uuid::append_uuid(&mut output, &id);
                black_box(&output);
            }),
            0
        );
    }
}

#[cfg(feature = "aes")]
#[test]
fn pre_expanded_aes_cipher_allocates_one_payload_sized_buffer() {
    use axutils::crypto::{AesCipher, AesMode};

    let plaintext = vec![0x42_u8; PAYLOAD_LEN];
    for mode in [AesMode::CbcPkcs7, AesMode::Gcm] {
        let cipher = AesCipher::from_key_bytes([0x11; 32], mode).unwrap();
        THREAD_LARGE_ALLOCS.with(|c| c.set(0));
        let container = cipher.encrypt(&plaintext).unwrap();
        let large_allocs = THREAD_LARGE_ALLOCS.with(Cell::get);
        assert_eq!(
            large_allocs, 1,
            "预展开 AesCipher ({mode:?}) 加密大载荷应仅分配 1 次载荷级缓冲区"
        );
        assert_eq!(cipher.decrypt(container).unwrap(), plaintext);
    }
}
