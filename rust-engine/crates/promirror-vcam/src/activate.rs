use std::ffi::c_void;
use std::sync::Mutex;

use windows::core::{implement, Error, IUnknown, Interface, PCWSTR, PROPVARIANT, PWSTR, Result, GUID};
use windows::Win32::Foundation::{BOOL, E_POINTER};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFActivate_Impl, IMFAttributes, IMFAttributes_Impl, IMFMediaSourceEx,
    MFCreateAttributes, MF_ATTRIBUTE_TYPE, MF_ATTRIBUTES_MATCH_TYPE,
};

use crate::source::ProMirrorMediaSource;

#[implement(IMFActivate)]
pub struct ProMirrorActivate {
    slot: usize,
    attrs: IMFAttributes,
    active_source: Mutex<Option<IMFMediaSourceEx>>,
}

impl ProMirrorActivate {
    pub unsafe fn create() -> Result<IMFActivate> {
        Self::create_for_slot(0)
    }

    pub unsafe fn create_for_slot(slot: usize) -> Result<IMFActivate> {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 8)?;
        let obj = Self {
            slot,
            attrs: attrs.unwrap(),
            active_source: Mutex::new(None),
        };
        Ok(obj.into())
    }
}

impl IMFActivate_Impl for ProMirrorActivate_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *ppv = std::ptr::null_mut();
            let mut guard = self.active_source.lock().unwrap();
            if guard.is_none() {
                *guard = Some(ProMirrorMediaSource::create(Some(&self.attrs), self.slot)?);
            }
            let src = guard.as_ref().unwrap();
            src.query(riid, ppv).ok()
        }
    }

    fn ShutdownObject(&self) -> Result<()> {
        let src = self.active_source.lock().unwrap().take();
        if let Some(s) = src {
            unsafe {
                let _ = s.Shutdown();
            }
        }
        Ok(())
    }

    fn DetachObject(&self) -> Result<()> {
        let _ = self.active_source.lock().unwrap().take();
        Ok(())
    }
}

impl IMFAttributes_Impl for ProMirrorActivate_Impl {
    fn GetItem(&self, guidkey: *const GUID, pvalue: *mut PROPVARIANT) -> Result<()> {
        let opt = if pvalue.is_null() { None } else { Some(pvalue) };
        unsafe { self.attrs.GetItem(guidkey, opt) }
    }

    fn GetItemType(&self, guidkey: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        unsafe { self.attrs.GetItemType(guidkey) }
    }

    fn CompareItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> Result<BOOL> {
        unsafe { self.attrs.CompareItem(guidkey, value) }
    }

    fn Compare(&self, ptheirs: Option<&IMFAttributes>, matchtype: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        unsafe { self.attrs.Compare(ptheirs, matchtype) }
    }

    fn GetUINT32(&self, guidkey: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetUINT32(guidkey) }
    }

    fn GetUINT64(&self, guidkey: *const GUID) -> Result<u64> {
        unsafe { self.attrs.GetUINT64(guidkey) }
    }

    fn GetDouble(&self, guidkey: *const GUID) -> Result<f64> {
        unsafe { self.attrs.GetDouble(guidkey) }
    }

    fn GetGUID(&self, guidkey: *const GUID) -> Result<GUID> {
        unsafe { self.attrs.GetGUID(guidkey) }
    }

    fn GetStringLength(&self, guidkey: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetStringLength(guidkey) }
    }

    fn GetString(
        &self,
        guidkey: *const GUID,
        pwszvalue: PWSTR,
        cchbufsize: u32,
        pcchlength: *mut u32,
    ) -> Result<()> {
        unsafe {
            let slice = if pwszvalue.is_null() {
                &mut []
            } else {
                std::slice::from_raw_parts_mut(pwszvalue.0, cchbufsize as usize)
            };
            let len_opt = if pcchlength.is_null() {
                None
            } else {
                Some(pcchlength)
            };
            self.attrs.GetString(guidkey, slice, len_opt)
        }
    }

    fn GetAllocatedString(
        &self,
        guidkey: *const GUID,
        ppwszvalue: *mut PWSTR,
        pcchlength: *mut u32,
    ) -> Result<()> {
        unsafe { self.attrs.GetAllocatedString(guidkey, ppwszvalue, pcchlength) }
    }

    fn GetBlobSize(&self, guidkey: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetBlobSize(guidkey) }
    }

    fn GetBlob(
        &self,
        guidkey: *const GUID,
        pbuf: *mut u8,
        cbbufsize: u32,
        pcbblobsize: *mut u32,
    ) -> Result<()> {
        unsafe {
            let slice = if pbuf.is_null() {
                &mut []
            } else {
                std::slice::from_raw_parts_mut(pbuf, cbbufsize as usize)
            };
            let len_opt = if pcbblobsize.is_null() {
                None
            } else {
                Some(pcbblobsize)
            };
            self.attrs.GetBlob(guidkey, slice, len_opt)
        }
    }

    fn GetAllocatedBlob(
        &self,
        guidkey: *const GUID,
        ppbuf: *mut *mut u8,
        pcbsize: *mut u32,
    ) -> Result<()> {
        unsafe { self.attrs.GetAllocatedBlob(guidkey, ppbuf, pcbsize) }
    }

    fn GetUnknown(&self, guidkey: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *ppv = std::ptr::null_mut();
            let unk: IUnknown = self.attrs.GetUnknown(guidkey)?;
            unk.query(riid, ppv).ok()
        }
    }

    fn SetItem(&self, guidkey: *const GUID, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.attrs.SetItem(guidkey, value) }
    }

    fn DeleteItem(&self, guidkey: *const GUID) -> Result<()> {
        unsafe { self.attrs.DeleteItem(guidkey) }
    }

    fn DeleteAllItems(&self) -> Result<()> {
        unsafe { self.attrs.DeleteAllItems() }
    }

    fn SetUINT32(&self, guidkey: *const GUID, unvalue: u32) -> Result<()> {
        unsafe { self.attrs.SetUINT32(guidkey, unvalue) }
    }

    fn SetUINT64(&self, guidkey: *const GUID, unvalue: u64) -> Result<()> {
        unsafe { self.attrs.SetUINT64(guidkey, unvalue) }
    }

    fn SetDouble(&self, guidkey: *const GUID, fvalue: f64) -> Result<()> {
        unsafe { self.attrs.SetDouble(guidkey, fvalue) }
    }

    fn SetGUID(&self, guidkey: *const GUID, guidvalue: *const GUID) -> Result<()> {
        unsafe { self.attrs.SetGUID(guidkey, guidvalue) }
    }

    fn SetString(&self, guidkey: *const GUID, wszvalue: &PCWSTR) -> Result<()> {
        unsafe { self.attrs.SetString(guidkey, *wszvalue) }
    }

    fn SetBlob(&self, guidkey: *const GUID, pbuf: *const u8, cbbufsize: u32) -> Result<()> {
        unsafe {
            let slice = if pbuf.is_null() {
                &[]
            } else {
                std::slice::from_raw_parts(pbuf, cbbufsize as usize)
            };
            self.attrs.SetBlob(guidkey, slice)
        }
    }

    fn SetUnknown(&self, guidkey: *const GUID, punknown: Option<&IUnknown>) -> Result<()> {
        unsafe { self.attrs.SetUnknown(guidkey, punknown) }
    }

    fn LockStore(&self) -> Result<()> {
        unsafe { self.attrs.LockStore() }
    }

    fn UnlockStore(&self) -> Result<()> {
        unsafe { self.attrs.UnlockStore() }
    }

    fn GetCount(&self) -> Result<u32> {
        unsafe { self.attrs.GetCount() }
    }

    fn GetItemByIndex(
        &self,
        unindex: u32,
        pguidkey: *mut GUID,
        pvalue: *mut PROPVARIANT,
    ) -> Result<()> {
        let opt = if pvalue.is_null() { None } else { Some(pvalue) };
        unsafe { self.attrs.GetItemByIndex(unindex, pguidkey, opt) }
    }

    fn CopyAllItems(&self, pdest: Option<&IMFAttributes>) -> Result<()> {
        unsafe { self.attrs.CopyAllItems(pdest) }
    }
}
