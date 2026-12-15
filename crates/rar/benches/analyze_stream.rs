//! Dissect the symbol stream of a RAR5 archive member (WinRAR or ours).
//!
//! Usage: cargo bench --bench analyze_stream -- <file.rar>...
//!
//! Prints, per member: container info (method, dict, sizes), then a per-block
//! table (block bytes, table symbols, literal/match/repeat/filter counts) and
//! global length/distance histograms. The same input compressed by WinRAR and
//! by rar-rs can be compared to locate parse-level differences.

use std::io::{Read, Seek, SeekFrom};

fn main() {
    for path in std::env::args().skip(1) {
        analyze(&path);
    }
}

fn analyze(path: &str) {
    let reader = match rar_rs::ArchiveReader::open(path) {
        Ok(r) => r,
        Err(e) => {
            println!("{path}: cannot open: {e}");
            return;
        }
    };
    let entries: Vec<rar_rs::Entry<'_>> = reader.entries().collect();
    let mut f = std::fs::File::open(path).unwrap();
    println!("== {path}: {} member(s)", entries.len());
    for e in &entries {
        let name = e.name();
        let packed = e.packed_size();
        let unpacked = e.unpacked_size();
        println!(
            "  [{}] method={} dict=2^{} solid={} packed={} unpacked={}",
            name,
            e.method(),
            e.comp_dict_size(),
            e.comp_solid(),
            packed,
            unpacked
        );
        if packed == 0 || unpacked == 0 || e.comp_solid() {
            println!("    (skipped: no data / solid chain)");
            continue;
        }
        f.seek(SeekFrom::Start(e.data_offset())).unwrap();
        let mut buf = vec![0u8; packed as usize];
        f.read_exact(&mut buf).unwrap();
        let variant = rar_rs::ArchiveVersion::v50_or_v70(e.comp_version() == 1); // RAR7 v70
        match rar_rs::internal::codec_bench::analyze_stream(
            &buf,
            unpacked,
            e.comp_dict_size(),
            variant,
        ) {
            Ok(a) => print_analysis(&a, &buf),
            Err(err) => println!("    analyze: {err}"),
        }
    }
}

fn print_analysis(a: &rar_rs::internal::codec_bench::StreamAnalysis, packed: &[u8]) {
    let n = a.blocks.len();
    println!(
        "    unpacked={} packed={} blocks={}",
        a.unpacked,
        packed.len(),
        n
    );
    // Aggregate table symbol counts.
    let mut nc = Vec::new();
    let mut dc = Vec::new();
    let mut ldc = Vec::new();
    let mut rc = Vec::new();
    let mut tabled = 0usize;
    let mut lit = 0u64;
    let mut mat = 0u64;
    let mut cmat = 0u64;
    let mut rep = 0u64;
    for b in &a.blocks {
        lit += b.literals;
        mat += b.matches;
        cmat += b.cache_matches;
        rep += b.repeats;
        if b.table_present {
            tabled += 1;
            nc.push(b.nc);
            dc.push(b.dc);
            ldc.push(b.ldc);
            rc.push(b.rc);
        }
    }
    let fmt = |v: &[usize]| -> String {
        if v.is_empty() {
            "n/a".into()
        } else {
            let avg: f64 = v.iter().sum::<usize>() as f64 / v.len() as f64;
            format!(
                "min={} max={} avg={:.1}",
                v.iter().min().unwrap(),
                v.iter().max().unwrap(),
                avg
            )
        }
    };
    println!(
        "    symbols: lit={} match={} cache={} repeat={} filter={}; tabled_blocks={}/{}",
        lit,
        mat,
        cmat,
        rep,
        a.blocks.iter().map(|b| b.filters).sum::<u64>(),
        tabled,
        n
    );
    println!(
        "    tables NC {} | DC {} | LDC {} | RC {}",
        fmt(&nc),
        fmt(&dc),
        fmt(&ldc),
        fmt(&rc)
    );
    println!(
        "    len_hist  [<2,2,3,4-15,16-63,64-255,256-1023,1024+]: {:?}",
        a.len_hist
    );
    println!(
        "    dist_hist [<4K,4K-64K,64K-1M,1M-4M,4M+]:     {:?}",
        a.dist_hist
    );
    println!(
        "    short_dist len2 [<16,<256,<4K,<64K,64K+]: {:?} | len3 {:?}",
        a.short_dist[0], a.short_dist[1]
    );
    if !a.filter_records.is_empty() {
        let mut types: Vec<(u8, u8, usize)> = Vec::new();
        for &(_, _, ty, ch) in &a.filter_records {
            match types.iter_mut().find(|(t, c, _)| *t == ty && *c == ch) {
                Some(entry) => entry.2 += 1,
                None => types.push((ty, ch, 1)),
            }
        }
        println!(
            "    filters: {} record(s), types (type, channels, count): {:?}",
            a.filter_records.len(),
            types
        );
        let first: Vec<(u64, u64, u8, u8)> = a.filter_records.iter().copied().take(4).collect();
        println!("    first filters (start, len, type, ch): {first:?}");
        let mut bytes = 0u64;
        for &(_, len, _, _) in &a.filter_records {
            bytes += len;
        }
        println!(
            "    filter bytes: {} of {} ({:.2}%)",
            bytes,
            a.unpacked,
            bytes as f64 * 100.0 / a.unpacked as f64
        );
        if std::env::var_os("RAR_RS_DUMP_FILTERS").is_some() {
            for &(start, len, ty, ch) in &a.filter_records {
                println!("    filter start={start} len={len} type={ty} ch={ch}");
            }
        }
    }
    // Block-size distribution summary.
    let mut sizes: Vec<u32> = a.blocks.iter().map(|b| b.block_size).collect();
    sizes.sort_unstable();
    let (mi, mx) = (*sizes.first().unwrap(), *sizes.last().unwrap());
    let avg: f64 = sizes.iter().map(|&s| s as f64).sum::<f64>() / sizes.len() as f64;
    let med = sizes[sizes.len() / 2];
    println!(
        "    block_bytes: min={} med={} avg={:.0} max={}",
        mi, med, avg, mx
    );
    // Literal share per block (the parse's shape).
    let lit_share: Vec<u64> = a
        .blocks
        .iter()
        .map(|b| (b.literals * 100).checked_div(b.out_bytes).unwrap_or(100))
        .collect();
    let p50 = lit_share.iter().filter(|&&v| v >= 50).count();
    let p85 = lit_share.iter().filter(|&&v| v >= 85).count();
    let p95 = lit_share.iter().filter(|&&v| v >= 95).count();
    println!(
        "    blocks by literal share: >=50%: {}  >=85%: {}  >=95%: {} (of {})",
        p50, p85, p95, n
    );
}
