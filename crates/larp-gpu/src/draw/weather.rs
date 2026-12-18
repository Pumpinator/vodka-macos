//! D3DMetal weather particle workaround. Only the known weather programs
//! read the title's R32_UINT slots with rawBufferLoad/rawBufferStore.
//! The update also leaves a zero instance count in the indirect draw.
//! Carry its live count to Sort and to the matching indirect draw.

use super::{HostList, HostPipeline, Lookup, ResourceType, Root, RootType, State, This, View};
use crate::askwhy::{Ask, Who};
use crate::barriers::{Wait, wait_for_copy};
use crate::pipeline::{WeatherParticles, weather_particles};
use crate::shadow::{self, Shadow, UploadUnavailable};
use std::sync::{Arc, Mutex, Weak};

/// The draw can be recorded on another list. Publish both addresses together
/// and check the backing copies on use so a reused address cannot redirect
/// the GPU copy to an unrelated resource. Don't hold either resource open.
#[derive(Clone)]
pub(super) struct Count {
    count: u64,
    args: u64,
    from: Weak<Shadow>,
    to: Weak<Shadow>,
}

static LATEST: Mutex<Option<Count>> = Mutex::new(None);

impl Count {
    fn copy(&self, list: &HostList, draw: Option<&Arc<Shadow>>) {
        let (Some(from), Some(to)) = (self.from.upgrade(), self.to.upgrade()) else { return };
        if draw.is_some_and(|actual| !Arc::ptr_eq(actual, &to))
            || !shadow::find(self.count, 4).is_some_and(|now| Arc::ptr_eq(&now, &from))
            || !shadow::find(self.args, 8).is_some_and(|now| Arc::ptr_eq(&now, &to))
        {
            return;
        }
        let src = from.offset(self.count);
        let dst = to.offset(self.args) + 4;
        // A single resource needs an intermediate buffer. Keep the original
        // arguments instead of issuing an illegal self-copy.
        if from.buffer == to.buffer {
            return;
        }
        from.refresh(list, self.count, 4, Ask::sized(Who::CopySource, 4));
        to.refresh(list, self.args + 4, 4, Ask::sized(Who::CopyDest, 4));
        to.gpu_writes(list, self.args + 4, 4);
        wait_for_copy(list, Wait::CopyBefore, &from.buffer, Some(&to.buffer));
        list.note_gpu_work();
        // SAFETY: an open list holds both live copies, checked to cover the
        // count and the second dword of the arguments, without overlap.
        unsafe { list.list.CopyBufferRegion(&to.buffer, dst, &from.buffer, src, 4) };
        wait_for_copy(list, Wait::CopyAfter, &from.buffer, Some(&to.buffer));
    }
}

impl State {
    fn weather_count(&self, p: &HostPipeline) -> Option<Count> {
        let (mut count, mut args) = (None, None);
        for stage in &p.stages {
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table) {
                if !matches!(u.kind, ResourceType::Srv | ResourceType::Uav) {
                    continue;
                }
                let &Root::Table(table) = self.roots_ref(true).get(usize::from(u.slot))? else { return None };
                let heap = self.heap_of(table)?;
                let handle = table.checked_add(u64::from(u.table_offset_dwords) * 4)?;
                if heap.samplers() || heap.handle(heap.index(handle)?)? != handle {
                    return None;
                }
                let view = crate::descriptor::view(handle)?;
                let Some((addr, size)) = crate::descriptor::host::buffer_range(&view) else { continue };
                let slot = match u.kind {
                    ResourceType::Srv if size >= 4 => &mut count,
                    ResourceType::Uav if size >= 8 => &mut args,
                    _ => continue,
                };
                // Never guess which of two distinct buffers to overwrite.
                if addr == 0 || !addr.is_multiple_of(4) || addr.checked_add(size).is_none()
                    || slot.replace(addr).is_some_and(|prev| prev != addr)
                {
                    return None;
                }
            }
        }
        let (count, args) = (count?, args?);
        let from = shadow::find(count, 4)?;
        let to = shadow::find(args, 8)?;
        if from.left(count) < 4 || to.left(args) < 8 {
            return None;
        }
        Some(Count { count, args, from: Arc::downgrade(&from), to: Arc::downgrade(&to) })
    }

    pub(super) fn weather_dispatch(&mut self, list: &HostList, p: &HostPipeline) {
        match weather_particles(self.pipeline as This) {
            Some(WeatherParticles::EndUpdate) => {
                self.weather_pending = self.weather_count(p);
                if let Ok(mut pair) = LATEST.lock() {
                    *pair = self.weather_pending.clone();
                }
            }
            Some(WeatherParticles::Sort) => {
                if let Some(pair) = self.weather_pending.take() {
                    pair.copy(list, None);
                }
            }
            Some(WeatherParticles::Update) => {
                self.weather_pending = None;
                if let Ok(mut pair) = LATEST.lock() {
                    *pair = None;
                }
            }
            _ => {}
        }
    }

    pub(super) fn weather_draw_count(&self, list: &HostList, arguments: u64, args: &Arc<Shadow>) {
        if weather_particles(self.pipeline as This) != Some(WeatherParticles::Draw) {
            return;
        }
        let latest = LATEST.lock().ok().and_then(|pair| pair.clone());
        if let Some(pair) = latest.filter(|pair| pair.args == arguments) {
            pair.copy(list, Some(args));
        }
    }

    /// Bind the innermost live shadow for the actual read range. The staged
    /// descriptor may refer to an enclosing buffer that never saw the UAV
    /// writes. Keep the original descriptor for unrelated shaders and views.
    pub(super) fn weather_slot(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        kind: ResourceType,
        view: &View,
    ) -> Lookup<u32> {
        let uav = kind == ResourceType::Uav;
        if !uav && kind != ResourceType::Srv {
            return Ok(None);
        }
        let Some((addr, len, typed)) = crate::descriptor::host::weather_buffer(view, uav) else {
            return Ok(None);
        };
        if (uav || !typed) && !crate::regions::in_taken(addr as usize, len as usize) {
            return Ok(None);
        }
        let Some(live) = shadow::try_find(addr, len)? else { return Ok(None) };
        let offset = live.offset(addr);
        let bias = offset & 15;
        if live.left(addr) < len || !bias.is_multiple_of(4) || (uav && bias != 0) {
            return Ok(None);
        }
        let slot = self.single(heap_key, host).ok_or(UploadUnavailable)?;
        let who = if uav { Who::TableUav } else { Who::TableSrv };
        live.refresh(list, addr, len, Ask::sized(who, len));
        if uav {
            live.gpu_writes(list, addr, len);
            host.raw_uav_at(slot, &live.buffer, offset, len);
        } else {
            host.raw_at(slot, &live.buffer, offset - bias, len + bias);
            host.set_shift(slot, bias as u32);
        }
        Ok(Some(slot))
    }
}
