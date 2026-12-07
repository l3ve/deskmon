use super::{append_located_text, Location, Parsed};
use objc2::{rc::autoreleasepool, AnyThread};
use objc2_foundation::NSData;
use objc2_pdf_kit::PDFDocument;

const MAX_PAGES: usize = 4096;
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

pub(super) fn parse(bytes: &[u8]) -> Result<Parsed, String> {
    // PDFKit objects stay on the parser's background thread, inside an autorelease pool.
    autoreleasepool(|_| {
        let data = NSData::with_bytes(bytes);
        let document = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }
            .ok_or("PDF 解析失败（文件可能已损坏）")?;
        if unsafe { document.isEncrypted() || document.isLocked() } {
            return Err("PDF 已加密，无法读取文字层".into());
        }
        let page_count = unsafe { document.pageCount() };
        if page_count == 0 {
            return Err("PDF 不包含可读取的页面".into());
        }

        let mut passages = Vec::new();
        let mut missing = Vec::new();
        let mut remaining_bytes = MAX_TEXT_BYTES;
        let last_page = page_count.min(MAX_PAGES);
        for page_number in 1..=last_page {
            let text = autoreleasepool(|_| {
                let page =
                    unsafe { document.pageAtIndex(page_number - 1) }.ok_or("页面读取失败")?;
                unsafe { page.string() }
                    .map(|text| text.to_string())
                    .filter(|text| !text.trim().is_empty())
                    .ok_or("无可提取文字层（扫描页或空白页）")
            });
            let text = match text {
                Ok(text) => text,
                Err(reason) => {
                    record_missing(&mut missing, page_number, page_number, reason);
                    continue;
                }
            };
            let accepted = text.floor_char_boundary(remaining_bytes.min(text.len()));
            append_located_text(
                &mut passages,
                Location::PdfPage { page: page_number },
                &text[..accepted],
            );
            if accepted < text.len() {
                record_missing(
                    &mut missing,
                    page_number,
                    page_count,
                    "剩余文字超过提取上限",
                );
                break;
            }
            remaining_bytes -= accepted;
        }
        if missing.last().map_or(0, |range| range.end) <= last_page && last_page < page_count {
            record_missing(
                &mut missing,
                last_page + 1,
                page_count,
                "超过可提取的页数上限",
            );
        }
        let reason = (!missing.is_empty()).then(|| {
            missing
                .iter()
                .map(PageRange::description)
                .collect::<Vec<_>>()
                .join("；")
        });
        if passages.is_empty() {
            return Err(reason.unwrap_or_else(|| "PDF 没有可检索的文字".into()));
        }
        Ok(Parsed {
            passages,
            missing: reason,
        })
    })
}

struct PageRange {
    start: usize,
    end: usize,
    reason: &'static str,
}

impl PageRange {
    fn description(&self) -> String {
        if self.start == self.end {
            format!("第 {} 页{}", self.start, self.reason)
        } else {
            format!("第 {}–{} 页{}", self.start, self.end, self.reason)
        }
    }
}

fn record_missing(ranges: &mut Vec<PageRange>, start: usize, end: usize, reason: &'static str) {
    if let Some(previous) = ranges.last_mut() {
        if previous.end + 1 == start && previous.reason == reason {
            previous.end = end;
            return;
        }
    }
    ranges.push(PageRange { start, end, reason });
}
