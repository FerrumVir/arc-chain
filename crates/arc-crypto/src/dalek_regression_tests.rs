use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::VartimeMultiscalarMul;

fn decode_compressed_edwards(hex_point: &str) -> CompressedEdwardsY {
    let bytes = hex::decode(hex_point).expect("pinned Edwards vector must be valid hex");
    CompressedEdwardsY::from_slice(&bytes).expect("pinned Edwards vector must be 32 bytes")
}

#[test]
fn rustsec_2026_0620_edwards_vartime_multiscalar_mul_negate_lazy_regression() {
    let points = [
        "9fcf3efa6d9a76544361721c251451d40f9b8ddfb6e5fa7f2f259511cb593cdf",
        "bf3f1a1b1eeffe7b314612bc48d227fe6b4af13d7ee2e4abe3466ecda70ba0d0",
        "35d9a062e4f3baf9f2c050e43bd9acf67781133c5ce256e7f5abdc29419164de",
    ]
    .map(|hex_point| {
        decode_compressed_edwards(hex_point)
            .decompress()
            .expect("pinned Edwards input point must decompress")
    });
    let expected = decode_compressed_edwards(
        "3467c6aa0cee2f61068fdcbd788b52ca056af230f04c5c3ba057f2eaaeb96b97",
    );

    for (index, point) in points.iter().enumerate() {
        assert!(
            point.is_torsion_free(),
            "pinned input point {index} must be torsion-free"
        );
    }

    let direct_sum = (points[0] + points[1] + points[2]).compress();
    assert_eq!(
        direct_sum, expected,
        "direct Edwards point sum must match pinned expected compressed point"
    );

    let result = EdwardsPoint::vartime_multiscalar_mul([Scalar::ONE; 3], points);
    let result_compressed = result.compress();
    let roundtripped = result_compressed
        .decompress()
        .expect("vartime_multiscalar_mul output must decompress to a valid Edwards point");
    let recompressed = roundtripped.compress();
    let mixed_sum = (roundtripped + result).compress();
    let doubled = (roundtripped + roundtripped).compress();
    assert_eq!(
        roundtripped, result,
        "vartime_multiscalar_mul output must match its decompressed on-curve point"
    );
    assert_eq!(
        recompressed, result_compressed,
        "decompressed vartime_multiscalar_mul output must recompress identically"
    );
    assert_eq!(
        mixed_sum, doubled,
        "vartime_multiscalar_mul output must preserve extended coordinate consistency"
    );
    assert!(
        roundtripped.is_torsion_free(),
        "vartime_multiscalar_mul output must remain torsion-free"
    );
    let actual_hex = hex::encode(result_compressed.as_bytes());
    let expected_hex = hex::encode(expected.as_bytes());
    assert_eq!(
        result_compressed, expected,
        "vartime_multiscalar_mul produced {actual_hex}, expected {expected_hex}"
    );
}
