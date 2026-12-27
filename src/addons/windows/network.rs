//! A dynamic Windows Filtering Platform session for one fresh AppContainer.
//! No global fallback, permanent filters, firewall toggle or elevation.
use super::{checked, wide, Sid};
use anyhow::{ensure, Context, Result};
use std::{
    mem::{size_of, size_of_val},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::HANDLE,
        NetworkManagement::WindowsFilteringPlatform::*,
        Security::*,
        System::{Rpc::RPC_C_AUTHN_WINNT, Threading::OpenProcessToken},
    },
};

const LAYERS: [GUID; 4] = [
    FWPM_LAYER_ALE_AUTH_CONNECT_V4,
    FWPM_LAYER_ALE_AUTH_CONNECT_V6,
    FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
    FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6,
];

fn same(a: GUID, b: GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

fn success(code: u32, operation: &str) -> Result<()> {
    ensure!(code == 0, "WFP {operation} failed ({code:#x})");
    Ok(())
}

#[must_use]
pub(super) struct Block {
    engine: HANDLE,
    ids: [u64; LAYERS.len()],
}

impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: our dynamic session owns exactly the objects it added.
        // Closing also aborts a transaction if installation failed.
        unsafe { FwpmEngineClose0(self.engine) };
    }
}

impl Block {
    pub(super) fn install(sid: &Sid) -> Result<Self> {
        // Accept only the shape of a specific package SID (S-1-15-2 plus
        // seven subauthorities), never a group such as All App Packages.
        // SAFETY: Sid owns a live SID from CreateAppContainerProfile.
        unsafe {
            ensure!(!sid.0.is_null() && IsValidSid(sid.0) != 0);
            ensure!((*GetSidIdentifierAuthority(sid.0)).Value == [0, 0, 0, 0, 0, 15]);
            ensure!(*GetSidSubAuthorityCount(sid.0) == 8 && *GetSidSubAuthority(sid.0, 0) == 2);
        }
        let session = FWPM_SESSION0 {
            flags: FWPM_SESSION_FLAG_DYNAMIC,
            txnWaitTimeoutInMSec: 1_000,
            ..Default::default()
        };
        let mut engine = null_mut();
        // SAFETY: local engine, caller's existing identity, valid session and output.
        success(
            unsafe { FwpmEngineOpen0(null(), RPC_C_AUTHN_WINNT, null(), &session, &mut engine) },
            "open",
        )?;
        let mut block = Self {
            engine,
            ids: [0; LAYERS.len()],
        };
        // SAFETY: session is live and no transaction is outstanding.
        success(unsafe { FwpmTransactionBegin0(engine, 0) }, "begin")?;
        for (id, layer) in block.ids.iter_mut().zip(LAYERS) {
            let mut condition = FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_ALE_PACKAGE_ID,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 {
                    r#type: FWP_SID,
                    Anonymous: FWP_CONDITION_VALUE0_0 { sid: sid.0.cast() },
                },
            };
            let mut name = wide("Entomatica isolated add-on");
            let mut weight = u64::MAX;
            let filter = FWPM_FILTER0 {
                displayData: FWPM_DISPLAY_DATA0 {
                    name: name.as_mut_ptr(),
                    description: null_mut(),
                },
                layerKey: layer,
                subLayerKey: FWPM_SUBLAYER_UNIVERSAL,
                weight: FWP_VALUE0 {
                    r#type: FWP_UINT64,
                    Anonymous: FWP_VALUE0_0 {
                        uint64: &mut weight,
                    },
                },
                numFilterConditions: 1,
                filterCondition: &mut condition,
                action: FWPM_ACTION0 {
                    r#type: FWP_ACTION_BLOCK,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: WFP copies the live display string, SID and typed
            // condition before returning. The output slot belongs to us.
            let code = unsafe { FwpmFilterAdd0(engine, &filter, null_mut(), id) };
            if code != 0 {
                // SAFETY: abandon only our current write transaction.
                unsafe { FwpmTransactionAbort0(engine) };
                success(code, "add package block")?;
            }
        }
        // SAFETY: all four additions succeeded in our transaction.
        success(unsafe { FwpmTransactionCommit0(engine) }, "commit")?;
        block.verify(sid)?;
        Ok(block)
    }

    fn verify(&self, sid: &Sid) -> Result<()> {
        for (id, layer) in self.ids.into_iter().zip(LAYERS) {
            let mut raw = null_mut();
            // SAFETY: WFP returns a single allocation for the filter and its values.
            success(
                unsafe { FwpmFilterGetById0(self.engine, id, &mut raw) },
                "read back",
            )?;
            ensure!(!raw.is_null());
            // SAFETY: validate count, pointer and union discriminant before
            // reading the SID. No references outlive this allocation.
            let matches = unsafe {
                let filter = &*raw;
                filter.filterId == id
                    && same(filter.layerKey, layer)
                    && same(filter.subLayerKey, FWPM_SUBLAYER_UNIVERSAL)
                    && filter.flags
                        & (FWPM_FILTER_FLAG_DISABLED
                            | FWPM_FILTER_FLAG_PERSISTENT
                            | FWPM_FILTER_FLAG_BOOTTIME)
                        == 0
                    && filter.action.r#type == FWP_ACTION_BLOCK
                    && filter.numFilterConditions == 1
                    && !filter.filterCondition.is_null()
                    && {
                        let condition = &*filter.filterCondition;
                        same(condition.fieldKey, FWPM_CONDITION_ALE_PACKAGE_ID)
                            && condition.matchType == FWP_MATCH_EQUAL
                            && condition.conditionValue.r#type == FWP_SID
                            && {
                                let actual: PSID = condition.conditionValue.Anonymous.sid.cast();
                                !actual.is_null()
                                    && IsValidSid(actual) != 0
                                    && EqualSid(actual, sid.0) != 0
                            }
                    }
            };
            // SAFETY: free exactly the allocation returned above.
            let mut allocation = raw.cast();
            unsafe { FwpmFreeMemory0(&mut allocation) };
            ensure!(matches, "WFP package filter mismatch");
        }
        Ok(())
    }

    pub(super) fn confirm(&self, child: &OwnedHandle, sid: &Sid) -> Result<()> {
        let mut token = null_mut();
        // SAFETY: the process is still suspended. Only query its primary token.
        checked(unsafe { OpenProcessToken(child.as_raw_handle(), TOKEN_QUERY, &mut token) })
            .context("opening isolated process token")?;
        // SAFETY: OpenProcessToken transferred the owned handle.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        // Pointer-aligned room for TOKEN_APPCONTAINER_INFORMATION and the SID.
        let mut buffer =
            [0usize; 1 + (SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
        let mut written = 0;
        // SAFETY: byte length matches the aligned output allocation.
        checked(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenAppContainerSid,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut written,
            )
        })
        .context("reading isolated process package")?;
        ensure!(written as usize >= size_of::<TOKEN_APPCONTAINER_INFORMATION>());
        // SAFETY: the returned package SID lives inside the buffer until comparison.
        let actual = unsafe {
            (*buffer.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer
        };
        ensure!(
            !actual.is_null() && unsafe { IsValidSid(actual) != 0 && EqualSid(actual, sid.0) != 0 },
            "isolated process package mismatch"
        );
        self.verify(sid)
    }
}
