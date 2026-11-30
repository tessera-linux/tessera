//! Identifiers from the interface lists in the VIctory source cited in research/06.

use super::Iid;

pub const fn iid(value: u128) -> Iid {
    let [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p] = value.to_be_bytes();
    [d, c, b, a, f, e, h, g, i, j, k, l, m, n, o, p]
}

pub const UNKNOWN: Iid = iid(0x0000000000000000c000000000000046);
pub const DEVICE_BASE: Iid = iid(0x189819f11db64b57be541821339b85f7);
pub const PAGEABLE: &[Iid] = &[
    iid(0x63ee58fb1268483586daf008ce62f0d6),
    iid(0x905db94ba00c41409df52b64ca9ea357),
    iid(0xc4fec28f79664e959f94f431cb56c3b8),
];

pub const DEVICE: &[Iid] = &[
    DEVICE_BASE,
    iid(0x77acce80638e4e658895c1f23386863e),
    iid(0x30baa41eb15b475ca0bb1af5c5b64328),
    iid(0x81dadc152bad439293c5101345c4aa98),
    iid(0xe865df17a9ee46f9a4633098315aa2e5),
    iid(0x8b4f173b2fea4b808f584307191ab95d),
    iid(0xc70b221b40e44a1789af025a0727a6dc),
    iid(0x5c014b5368a14b9b8bd1dd6046b9358b),
    iid(0x728f1fa2ea114a9f9b529b42a484d5c9),
    iid(0x5405c344d457444eb4dd2366e45aee39),
];

pub const LIST: &[Iid] = &[
    iid(0x7116d91ce7e447ceb8c6ec8168f437e5),
    iid(0x5b160d0fac1b41858ba8b3ae42a5a455),
    iid(0x553103fb1fe74557bb38946d7d0e7ca7),
    iid(0x38c3e585ff17412c91504fc6f9d72a28),
    iid(0x6fda83a7b84c4e389ac8c7bd22016b3d),
    iid(0x8754318ed3a9454198cf645b50dc4874),
    iid(0x550508594024474c98cf645b51dc4874),
    iid(0xc38278904024474c98cf645b51dc4874),
];

pub const QUEUE: &[Iid] = &[iid(0x0ec870a65d7e4c228cfc5baae07616ed)];

pub const RESOURCE: &[Iid] = &[iid(0x696442bea72e4059bc795b5c98040fad)];

pub const HEAP: &[Iid] = &[iid(0x6b3b25026e5145b390ee9884265e8df3)];

pub const FENCE: &[Iid] = &[
    iid(0x0a753dcfc4d84b91adf6be5a60d95a76),
    iid(0x433685fee22b4ca0a8dbb5b4f4dd0e4a),
];

pub const DESCRIPTOR_HEAP: &[Iid] = &[iid(0x8efb471d616c4f4990f7127bb763fa51)];

pub const PIPELINE: &[Iid] = &[iid(0x765a30f3f6244c6fa828ace948622445)];

pub const ALLOCATOR: &[Iid] = &[iid(0x6102dee4af594b09b999b44d73f09b24)];

pub const ROOT: &[Iid] = &[iid(0xc54a6b6672df4ee88be5a946a1429214)];

pub const SIGNATURE: &[Iid] = &[iid(0xc36a797cec804f0a8985a7b2475082d1)];

pub const QUERY: &[Iid] = &[iid(0x0d9658aeed45469ea61d970ec583cab4)];

pub const DXGI_DEVICE: &[Iid] = &[
    iid(0x54ec77fa137744e68c3288fd5f44c84c),
    iid(0x77db970f627648baba28070143b4392c),
    iid(0x05008617fbfd4051a790144884b4f6a9),
];

pub const DXGI_ADAPTER: &[Iid] = &[
    iid(0x2411e7e112ac4ccfbd149798e8534dc0),
    iid(0x29038f613839462691fd086879011a05),
    iid(0x0aa1ae0afa0e4b848644e05ff8e5acb5),
];

pub const DXGI_FACTORY: &[Iid] = &[
    iid(0x7b7166ec21c744aeb21ac9ae321ae369),
    iid(0x770aae78f26f4dbaa829253c83d1b387),
    iid(0x50c83a1ce0724c4887b03630fa36a6d0),
];

pub const DXGI_OUTPUT: &[Iid] = &[iid(0xae02eedbc73546908d525a8dc20213aa)];

pub const INTERFACES: [&[Iid]; 16] = [
    DEVICE,
    LIST,
    QUEUE,
    RESOURCE,
    HEAP,
    FENCE,
    DESCRIPTOR_HEAP,
    PIPELINE,
    ALLOCATOR,
    ROOT,
    SIGNATURE,
    QUERY,
    DXGI_DEVICE,
    DXGI_ADAPTER,
    DXGI_FACTORY,
    DXGI_OUTPUT,
];
