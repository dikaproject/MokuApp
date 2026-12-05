//! The Windows Search index through its OLE DB provider (`Search.CollatorDSO`): one connection,
//! kept open for as long as the helper process lives, and one command per query.
//!
//! This is the only place in the launcher that touches the search stack (`msdasql`-style OLE DB
//! services, the indexer's client libraries and the shell property system they pull in). It is
//! compiled into `moku.exe` but only ever *called* from the helper process
//! (`moku.exe --file-search`, see `server.rs`); the island never reaches this code, so none of
//! those libraries load into it.
//!
//! The rows are read with a fixed accessor: the item's URL and type as strings and the modified
//! time as a `FILETIME`. Everything else (ranking, cleaning the URL up) is pure and lives in
//! `query.rs`.

use std::ffi::c_void;

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Search::{
    DBACCESSOR_ROWDATA, DBBINDING, DBMEMOWNER_CLIENTOWNED, DBPARAMIO_NOTPARAM, DBPART_LENGTH, DBPART_STATUS, DBPART_VALUE, DBSTATUS_S_OK, DBTYPE_FILETIME, DBTYPE_WSTR, HACCESSOR, IAccessor, ICommandText,
    IDBCreateCommand, IDBCreateSession, IDBInitialize, IRowset,
};
use windows::core::{GUID, HSTRING, IUnknown, Interface};

/// `CLSID_CollatorDataSource` (searchapi.h): the Windows Search OLE DB provider.
const CLSID_COLLATOR: GUID = GUID::from_u128(0x9e175b8b_f52a_11d8_b9a5_505054503030);
/// `DBGUID_DEFAULT`: the provider's own dialect (Windows Search SQL).
const DBGUID_DEFAULT: GUID = GUID::from_u128(0xc8b521fb_5cf3_11ce_ade5_00aa0044773d);

/// UTF-16 units kept of a URL (a path longer than this is cut and skipped, see [`read_rows`]).
const URL_CAP: usize = 1024;
const KIND_CAP: usize = 40;
/// Rows fetched per call.
const BATCH: usize = 32;
/// 100 ns ticks between 1601-01-01 and 1970-01-01.
const EPOCH_GAP_SECS: i64 = 11_644_473_600;

/// What the index returned for one item.
#[derive(Clone, Debug, PartialEq)]
pub struct Raw {
    /// `System.ItemUrl` (`file:C:/Users/x/a.txt`).
    pub url: String,
    /// `System.ItemType` (`.pdf`, `Directory`).
    pub kind: String,
    /// `System.DateModified`, Unix seconds (0 = unknown).
    pub modified: i64,
}

/// The layout the provider writes a row into (`#[repr(C)]` so the binding offsets are real).
#[repr(C)]
struct Row {
    url_status: u32,
    url_len: usize,
    url: [u16; URL_CAP],
    kind_status: u32,
    kind_len: usize,
    kind: [u16; KIND_CAP],
    date_status: u32,
    date: u64,
}

impl Row {
    fn zeroed() -> Box<Row> {
        // All fields are plain integers: zero is a valid value for every one of them.
        Box::new(Row { url_status: 0, url_len: 0, url: [0; URL_CAP], kind_status: 0, kind_len: 0, kind: [0; KIND_CAP], date_status: 0, date: 0 })
    }
}

/// An open connection to the index. COM must be initialised on the calling thread and the
/// session must stay on it.
pub struct Session {
    source: IDBInitialize,
    create: IDBCreateCommand,
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            let _ = self.source.Uninitialize();
        }
    }
}

fn err(what: &str, e: windows::core::Error) -> String {
    format!("{what}: {e}")
}

impl Session {
    /// Connect to the local index. Fails when the Windows Search service is off or its provider
    /// is not registered (a Windows edition without it).
    pub fn open() -> Result<Session, String> {
        unsafe {
            let source: IDBInitialize = CoCreateInstance(&CLSID_COLLATOR, None, CLSCTX_INPROC_SERVER).map_err(|e| err("search provider", e))?;
            source.Initialize().map_err(|e| err("search connect", e))?;
            let create = (|| -> windows::core::Result<IDBCreateCommand> {
                let sessions: IDBCreateSession = source.cast()?;
                sessions.CreateSession(None::<&IUnknown>, &IDBCreateCommand::IID)?.cast()
            })();
            match create {
                Ok(create) => Ok(Session { source, create }),
                Err(e) => {
                    let _ = source.Uninitialize();
                    Err(err("search session", e))
                }
            }
        }
    }

    /// Run `sql` (Windows Search SQL; built by `query::sql`) and read at most `max` rows.
    pub fn query(&self, sql: &str, max: usize) -> Result<Vec<Raw>, String> {
        unsafe {
            let cmd: ICommandText = self.create.CreateCommand(None::<&IUnknown>, &ICommandText::IID).and_then(|u| u.cast()).map_err(|e| err("search command", e))?;
            cmd.SetCommandText(&DBGUID_DEFAULT, &HSTRING::from(sql)).map_err(|e| err("search text", e))?;
            let mut rowset: Option<IUnknown> = None;
            cmd.Execute(None::<&IUnknown>, &IRowset::IID, None, None, Some(&mut rowset)).map_err(|e| err("search run", e))?;
            let rowset: IRowset = rowset.ok_or("search: no rows object")?.cast().map_err(|e| err("search rows", e))?;
            read_rows(&rowset, max)
        }
    }
}

/// Releases the accessor when dropped.
struct Accessor<'a> {
    iface: &'a IAccessor,
    handle: HACCESSOR,
}

impl Drop for Accessor<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.iface.ReleaseAccessor(self.handle, None);
        }
    }
}

fn binding(ordinal: usize, value: usize, length: Option<usize>, status: usize, wtype: u16, max_bytes: usize) -> DBBINDING {
    let mut b = DBBINDING::default();
    b.iOrdinal = ordinal;
    b.obValue = value;
    b.obStatus = status;
    b.dwPart = (DBPART_VALUE.0 | DBPART_STATUS.0) as u32;
    if let Some(l) = length {
        b.obLength = l;
        b.dwPart |= DBPART_LENGTH.0 as u32;
    }
    b.dwMemOwner = DBMEMOWNER_CLIENTOWNED.0 as u32;
    b.eParamIO = DBPARAMIO_NOTPARAM.0 as u32;
    b.cbMaxLen = max_bytes;
    b.wType = wtype;
    b
}

fn wide(buf: &[u16], len_bytes: usize, status: u32) -> Option<String> {
    if status != DBSTATUS_S_OK.0 as u32 {
        return None;
    }
    let units = len_bytes / 2;
    // A value that did not fit was truncated by the provider: an incomplete path is useless.
    (units > 0 && units < buf.len()).then(|| String::from_utf16_lossy(&buf[..units]))
}

fn read_rows(rowset: &IRowset, max: usize) -> Result<Vec<Raw>, String> {
    unsafe {
        let accessor: IAccessor = rowset.cast().map_err(|e| err("search accessor", e))?;
        let bindings = [
            binding(1, std::mem::offset_of!(Row, url), Some(std::mem::offset_of!(Row, url_len)), std::mem::offset_of!(Row, url_status), DBTYPE_WSTR.0 as u16, URL_CAP * 2),
            binding(2, std::mem::offset_of!(Row, kind), Some(std::mem::offset_of!(Row, kind_len)), std::mem::offset_of!(Row, kind_status), DBTYPE_WSTR.0 as u16, KIND_CAP * 2),
            binding(3, std::mem::offset_of!(Row, date), None, std::mem::offset_of!(Row, date_status), DBTYPE_FILETIME.0 as u16, 8),
        ];
        let mut handle = HACCESSOR::default();
        accessor.CreateAccessor(DBACCESSOR_ROWDATA.0 as u32, bindings.len(), bindings.as_ptr(), size_of::<Row>(), &mut handle, None).map_err(|e| err("search columns", e))?;
        let accessor = Accessor { iface: &accessor, handle };
        let mut row = Row::zeroed();
        let mut out = Vec::new();
        'batches: while out.len() < max {
            let mut obtained = 0usize;
            let mut handles = [0usize; BATCH];
            // The wrapper takes `HROW**` as a slice: element 0 points at our buffer, the slice length is the row count.
            let mut ptrs: [*mut usize; BATCH] = [std::ptr::null_mut(); BATCH];
            ptrs[0] = handles.as_mut_ptr();
            rowset.GetNextRows(0, 0, &mut obtained, &mut ptrs).map_err(|e| err("search fetch", e))?;
            if obtained == 0 {
                break;
            }
            let obtained = obtained.min(BATCH);
            let mut full = false;
            for &h in &handles[..obtained] {
                if rowset.GetData(h, accessor.handle, (&mut *row as *mut Row).cast::<c_void>()).is_err() {
                    continue;
                }
                let (Some(url), kind) = (wide(&row.url, row.url_len, row.url_status), wide(&row.kind, row.kind_len, row.kind_status)) else { continue };
                let modified = if row.date_status == DBSTATUS_S_OK.0 as u32 { (row.date / 10_000_000) as i64 - EPOCH_GAP_SECS } else { 0 };
                out.push(Raw { url, kind: kind.unwrap_or_default(), modified: modified.max(0) });
                if out.len() >= max {
                    full = true;
                    break;
                }
            }
            let _ = rowset.ReleaseRows(obtained, handles.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut());
            if full {
                break 'batches;
            }
        }
        Ok(out)
    }
}
