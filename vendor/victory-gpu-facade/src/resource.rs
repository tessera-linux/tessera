//! What VIctory's HLE hands to the GPU layer at device creation: the title's allocator (used for the
//! memory of committed resources and heaps) and two page mappers (used by the queue's
//! `CopyPageMappingsBatchX`). The shim has the same three hooks (`tessera_shim::hooks`, written to
//! mirror these), so they are forwarded as they are.

pub use tessera_shim::hooks::{
    AllocRoutine, FreeRoutine, ManyPageMapper, PageMapper, use_allocator, use_many_page_mapper, use_page_mapper,
};
