//! The mock's only source of variation: a fixed hash of (seed, market, what, index). FNV-1a over
//! the inputs' bytes, then SplitMix64's finalizer to spread the bits. The same inputs give the same
//! value on every platform, forever; changing this changes every generated price.

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// What a hashed value is for, so different uses never share values.
#[derive(Clone, Copy)]
pub enum Tag {
    WickHigh,
    WickLow,
    Volume,
    /// The noise level at this index in the market's levels.
    Level(u8),
}

impl Tag {
    fn byte(self) -> u8 {
        match self {
            Tag::WickHigh => 1,
            Tag::WickLow => 2,
            Tag::Volume => 3,
            Tag::Level(k) => 16 + k,
        }
    }
}

pub fn mix(seed: u64, symbol: &str, tag: Tag, index: i64) -> u64 {
    let mut h = FNV_OFFSET;
    let mut eat = |b: u8| {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    };
    seed.to_le_bytes().into_iter().for_each(&mut eat);
    symbol.bytes().for_each(&mut eat);
    // 0xff never occurs in UTF-8, so the symbol's end is unambiguous.
    eat(0xff);
    eat(tag.byte());
    index.to_le_bytes().into_iter().for_each(&mut eat);
    splitmix(h)
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A value in `[-amplitude, amplitude]`.
pub fn signed(h: u64, amplitude: i128) -> i128 {
    let span = (2 * amplitude + 1) as u128;
    (u128::from(h) % span) as i128 - amplitude
}

/// A value in `[0, max]`.
pub fn unsigned(h: u64, max: i128) -> i128 {
    (u128::from(h) % (max as u128 + 1)) as i128
}
