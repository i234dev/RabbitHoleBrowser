//! Per-axis subgrid inputs. Parent track geometry is immutable; child sizing
//! must not maximize inherited tracks or invent implicit ones.
use std::rc::Rc;
use std::sync::Arc;
use std::cell::Cell;

use super::{size_tracks_with_space, Contribution, GridGeometry, GridItem, GridSpace, MeasurePhase, Sizing, Track, TrackList};
use crate::block::Layouter;
use crate::flex::ItemEdges;
use crate::tree::{Formatting, LayoutBox, WmKind};
use rabbithole_style::{ComputedStyle, ContentDistribution, ItemAlign, Length, SubgridLineNames, TrackListItem};

/// A per-layout cap on newly introduced recursive subgrid work. Exhaustion is
/// explicit: the engine's tab panic boundary reports the failed layout. It
/// never returns a truncated contribution set as valid geometry.
pub(crate) struct WorkBudget {
    remaining:usize,
    depth:Option<Rc<Cell<usize>>>,
}
impl Default for WorkBudget {
    fn default()->Self {Self{remaining:1_000_000,depth:None}}
}
pub(super) struct DepthGuard(Rc<Cell<usize>>);
impl Drop for DepthGuard {
    fn drop(&mut self) {self.0.set(self.0.get().saturating_sub(1));}
}
impl WorkBudget {
    #[cfg(test)]
    pub(super) fn limited_for_test(remaining:usize)->Self {Self{remaining,depth:None}}

    pub(super) fn charge(&mut self,work:usize) {
        let Some(remaining)=self.remaining.checked_sub(work) else {panic!("Subgrid layout work budget exceeded");};
        self.remaining=remaining;
    }
    fn enter(&mut self,work:usize)->DepthGuard {
        if self.depth.as_ref().is_some_and(|depth|depth.get()>=128) {panic!("Subgrid layout recursion budget exceeded");}
        self.charge(work);
        let depth=self.depth.get_or_insert_with(||Rc::new(Cell::new(0)));
        depth.set(depth.get()+1);DepthGuard(depth.clone())
    }

    /// Independent ordinary Grid sizing can recurse through item estimates
    /// as well as subgrid projection. Share the same depth counter and keep
    /// its RAII guard alive for the entire sizing operation.
    pub(super) fn enter_sizing_operation(&mut self)->DepthGuard {self.enter(1)}

    /// Reserve work before helpers clone full placement track/name lists.
    pub(super) fn tracks(&mut self,list:&TrackList) {
        self.charge(list.tracks.len().saturating_mul(8));
        for names in &list.names {
            self.charge(1);
            for name in names {self.charge(name.len().saturating_add(1));}
        }
    }

    /// Each scoped measure visits the entire subtree to count it, invalidate
    /// before layout, and invalidate after restoration. Charge before growing
    /// the pending stack or installing any temporary style.
    pub(super) fn subtree(&mut self,node:&LayoutBox) {
        self.charge(3);
        let mut pending=vec![node];
        while let Some(node)=pending.pop() {
            self.charge(node.children.len().saturating_mul(3));
            pending.extend(node.children.iter());
        }
    }
}

pub(super) fn source_work(source:&Option<AxisInheritance>)->usize {
    match source {
        Some(AxisInheritance::Tracks(axis))=>axis.sizes.len().saturating_mul(8).saturating_add(axis.names.iter().flatten().map(|name|name.len()).fold(0,usize::saturating_add)),
        _=>1,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SharedTracks {
    pub(super) sizes: Vec<f32>,
    pub(super) starts: Vec<f32>,
    pub(super) names: Vec<Vec<String>>,
    named_areas: Option<Arc<Vec<super::NamedTrackArea>>>,
    pub(super) collapsed: Vec<bool>,
    pub(super) gap: f32,
    /// Placement-only geometry must not resolve cyclic percentage edges.
    pub(super) definite: bool,
    /// Parent and local sizing axes differ after an odd number of WM
    /// wrappers. Preserve provenance separately from placement geometry.
    pub(super) crossed_axes: bool,
    /// The exporting Grid has a perpendicular row sizing input for fitting
    /// the receiving orthogonal subgrid's independent inline tracks.
    pub(super) orthogonal_inline_fit: bool,
    /// Accumulated ancestor edge layers at internal track boundaries. A
    /// nested subgrid must retain its parent's own gap adjustments as well.
    edge_before: Vec<f32>,
    edge_after: Vec<f32>,
    pub(super) inset_start: f32,
    pub(super) inset_end: f32,
    /// Columns reversed for an RTL subgrid of a left-to-right geometry: its
    /// line 1 is the parent's last line; it lays out mirrored.
    pub(super) flipped: bool,
}

/// A baseline-aligned descendant of a subgrid: the group is in the
/// exporting box's axes, and movement stays in the item's local axes.
#[derive(Clone, Debug)]
pub(crate) struct SharedBaseline {
    pub(super) path: Vec<u32>,
    pub(super) track: usize,
    pub(super) end: bool,
    pub(super) rows: bool,
    pub(super) ascent: f32,
    pub(super) shim: f32,
    pub(super) item_rows: bool,
    pub(super) item_end: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum AxisInheritance {
    Tracks(Arc<SharedTracks>),
    /// A request along a lanes parent's stacking axis makes that child
    /// axis a stacking axis as well (Grid3 §3.2).
    Stacking,
}

impl AxisInheritance {
    pub(super) fn with_orthogonal_inline_fit(mut self) -> Self {
        if let Self::Tracks(tracks) = &mut self {
            Arc::make_mut(tracks).orthogonal_inline_fit = true;
        }
        self
    }
}

impl SharedTracks {
    pub(super) fn extent(&self) -> f32 {
        self.starts.last().zip(self.sizes.last()).map_or(0., |(p,s)| p+s)
    }
    fn reversed(&self) -> Self {
        let extent=self.extent();
        let mut result=self.clone();
        result.starts=self.starts.iter().zip(&self.sizes).rev().map(|(p,s)| extent-p-s).collect();
        result.sizes.reverse();result.collapsed.reverse();result.names.reverse();
        if let Some(areas) = &mut result.named_areas {
            let last_line = result.sizes.len();
            for area in Arc::make_mut(areas) {
                area.lines = area.lines.map(|line| last_line - line);
            }
        }
        result.edge_before=self.edge_after.iter().rev().copied().collect();
        result.edge_after=self.edge_before.iter().rev().copied().collect();
        std::mem::swap(&mut result.inset_start,&mut result.inset_end);
        result
    }
}

fn reverse(source: Option<AxisInheritance>) -> Option<AxisInheritance> {
    source.map(|source| match source {
        AxisInheritance::Tracks(tracks)=>AxisInheritance::Tracks(Arc::new(tracks.reversed())),
        AxisInheritance::Stacking=>AxisInheritance::Stacking,
    })
}

/// Shared input geometry is in physical order before the child applies its
/// own writing mode and direction.
pub(super) fn physical_columns(source: AxisInheritance, mirrored: bool) -> AxisInheritance {
    match source {
        AxisInheritance::Tracks(tracks) if mirrored => AxisInheritance::Tracks(Arc::new(tracks.reversed())),
        source => source,
    }
}

pub(super) fn reverse_contributions(contributions: &mut [Contribution], count: usize) {
    for contribution in contributions {
        let start = contribution.start;
        contribution.start = count.saturating_sub(contribution.end);
        contribution.end = count.saturating_sub(start);
        if let Some(tag) = &mut contribution.baseline {
            *tag = tag.reversed(count);
        }
    }
}

fn wrapper_reverses_axis(rows: bool, kind: WmKind) -> bool {
    matches!((rows, kind), (true, WmKind::Ccw | WmKind::Flip) | (false, WmKind::Cw))
}

/// Translate the inner grid's baseline groups to the wrapper's shared
/// lines. The shim still moves the descendant in its original local axis.
pub(crate) fn project_wrapper_baselines(b: &mut LayoutBox) {
    let mut exported = Vec::new();
    if let Some(list) = b.children.first().and_then(|inner| inner.subgrid_baselines.as_deref()) {
        for baseline in list {
            let rows = baseline.rows ^ (b.wm_kind != WmKind::Flip);
            let Some(tracks) = shared(b, rows) else { continue };
            let mut baseline = baseline.clone();
            baseline.rows = rows;
            if wrapper_reverses_axis(rows, b.wm_kind) {
                baseline.track = tracks.sizes.len().saturating_sub(baseline.track.saturating_add(1));
                baseline.end = !baseline.end;
            }
            baseline.path.insert(0, 0);
            exported.push(baseline);
        }
    }
    b.subgrid_baselines = (!exported.is_empty()).then(|| Box::new(exported));
}

/// Express parent-space sources in a writing-mode wrapper's inner space.
pub(super) fn through_wrapper(columns: Option<AxisInheritance>, rows: Option<AxisInheritance>, kind: WmKind) -> (Option<AxisInheritance>,Option<AxisInheritance>) {
    if kind == WmKind::Flip {
        return (columns, reverse(rows));
    }
    let crossed=|source:Option<AxisInheritance>|source.map(|mut source| {
        if let AxisInheritance::Tracks(axis)=&mut source {
            let axis=Arc::make_mut(axis);axis.crossed_axes=!axis.crossed_axes;
        }
        source
    });
    let inner_columns=crossed(if kind==WmKind::Ccw {reverse(rows)} else {rows});
    let inner_rows=crossed(if kind==WmKind::Cw {reverse(columns)} else {columns});
    (inner_columns,inner_rows)
}

pub(crate) fn requests(b: &LayoutBox) -> (bool,bool) {
    if b.wm_wrapper {
        return b.children.first().map_or((false, false), |inner| {
            let (columns, rows) = requests(inner);
            if b.wm_kind == WmKind::Flip { (columns, rows) } else { (rows, columns) }
        });
    }
    // Layout and paint containment make the grid independent (CSS Contain
    // §3.2/§3.4): a contained `subgrid` behaves as a standalone grid. Size
    // query containers have layout containment (CSS Conditional 5 §6.1).
    if b.formatting!=Formatting::Grid||b.style.contain_layout||b.style.contain_paint||b.style.container_size||b.style.container_inline {return (false,false);}
    let requested=|list:&[TrackListItem]| matches!(list.first(),Some(TrackListItem::Subgrid{..}));
    (requested(&b.style.grid_template_columns),requested(&b.style.grid_template_rows))
}

/// Fixed line-name groups establish the automatic span without materializing
/// repeats. Auto-fill then fills the resulting used span; it cannot enlarge
/// the span from which its own repetition count is determined.
pub(super) fn automatic_span(b:&LayoutBox,rows:bool)->Option<usize> {
    if b.wm_wrapper {
        let inner_rows = rows ^ (b.wm_kind != WmKind::Flip);
        return b.children.first().and_then(|inner| automatic_span(inner, inner_rows));
    }
    if b.formatting!=Formatting::Grid {return None;}
    let list=if rows {&b.style.grid_template_rows} else {&b.style.grid_template_columns};
    let Some(TrackListItem::Subgrid{line_names})=list.first() else {return None;};
    let lines=line_names.iter().map(|part|match part {
        SubgridLineNames::Names(_)=>1,
        SubgridLineNames::Repeat{count:Some(count),names}=>names.len().saturating_mul(*count as usize),
        SubgridLineNames::Repeat{count:None,..}=>0,
    }).fold(0,usize::saturating_add);
    Some(lines.saturating_sub(1).max(1))
}

pub(super) fn shared(b: &LayoutBox, rows: bool) -> Option<Arc<SharedTracks>> {
    match if rows {&b.grid_rows} else {&b.grid_columns} {
        Some(AxisInheritance::Tracks(tracks))=>Some(tracks.clone()),
        _=>None,
    }
}

pub(super) fn inherits_stacking(b: &LayoutBox) -> bool {
    matches!(b.grid_columns.as_ref(),Some(AxisInheritance::Stacking)) || matches!(b.grid_rows.as_ref(),Some(AxisInheritance::Stacking))
}

pub(super) fn rows(b:&LayoutBox)->Option<bool> {
    if matches!(b.grid_rows.as_ref(),Some(AxisInheritance::Tracks(_))) || matches!(b.grid_columns.as_ref(),Some(AxisInheritance::Stacking)) {Some(true)}
    else if matches!(b.grid_columns.as_ref(),Some(AxisInheritance::Tracks(_))) || matches!(b.grid_rows.as_ref(),Some(AxisInheritance::Stacking)) {Some(false)}
    else {None}
}

pub(super) fn gap(b:&LayoutBox, rows:bool, reference:f32)->f32 {
    let (value,normal)=if rows {(b.style.row_gap,b.style.row_gap_normal)} else {(b.style.column_gap,b.style.column_gap_normal)};
    if normal {
        if let Some(tracks)=shared(b,rows) {return tracks.gap;}
    }
    value.resolve_or_zero(reference)
}

/// Capture the used parent section, retaining collapsed tracks and actual
/// distributed positions. Local line numbering starts at this section.
pub(super) fn section(list:&TrackList, positions:&[f32], start:usize, end:usize, gap:f32, names:bool)->AxisInheritance {
    let start=start.min(list.tracks.len().saturating_sub(1));
    let end=end.max(start+1).min(list.tracks.len());
    let origin=positions.get(start).copied().unwrap_or(0.);
    let before=|i:usize|list.inherited.as_ref().map_or(0.,|parent|if i==0 {parent.inset_start} else {parent.edge_before[i]+(gap-parent.gap)*0.5});
    let after=|i:usize|list.inherited.as_ref().map_or(0.,|parent|if i+1==parent.sizes.len() {parent.inset_end} else {parent.edge_after[i]+(gap-parent.gap)*0.5});
    let mut line_names = if names { list.names[start..=end].to_vec() } else { vec![Vec::new(); end-start+1] };
    let mut named_areas = Vec::new();
    // Implicit names mark the part of a named area covered by this section.
    // Authored line names are copied only where the corresponding line exists.
    if let Some(areas) = list.named_areas.as_deref().filter(|_| names) {
        for area in areas {
            let [first, last] = area.lines;
            let overlaps = first != last && first.min(last) < end && first.max(last) > start;
            let lines = area.lines.map(|line| line.clamp(start, end) - start);
            for (index, suffix) in ["start", "end"].into_iter().enumerate() {
                let copied = (start..=end).contains(&area.lines[index]);
                if copied == overlaps {
                    continue;
                }
                let name = format!("{}-{suffix}", area.name);
                let names = &mut line_names[lines[index]];
                if overlaps {
                    names.push(name);
                } else if let Some(position) = names.iter().rposition(|other| other == &name) {
                    names.remove(position);
                }
            }
            if overlaps {
                named_areas.push(super::NamedTrackArea { name: area.name.clone(), lines });
            }
        }
    }
    let tracks=SharedTracks {
        sizes:list.tracks[start..end].iter().map(|t|t.base).collect(),
        starts:positions[start..end].iter().map(|p|p-origin).collect(),
        names:line_names,
        named_areas:(!named_areas.is_empty()).then(|| Arc::new(named_areas)),
        collapsed:list.tracks[start..end].iter().map(|t|t.collapsed).collect(),
        gap,
        definite:list.inherited.as_ref().is_none_or(|parent|parent.definite),
        crossed_axes:list.inherited.as_ref().is_some_and(|parent|parent.crossed_axes),
        orthogonal_inline_fit:false,
        edge_before:(start..end).map(|i|if i==start {0.} else {before(i)}).collect(),
        edge_after:(start..end).map(|i|if i+1==end {0.} else {after(i)}).collect(),
        inset_start:if start<end {before(start)} else {0.},
        inset_end:if start<end {after(end-1)} else {0.},
        flipped:false,
    };
    AxisInheritance::Tracks(Arc::new(tracks))
}

/// Expand only as far as the inherited line count; repeats remain bounded
/// even when their specified count is huge.
pub(super) fn local_names(spec:&[SubgridLineNames], count:usize)->Vec<Vec<String>> {
    let fixed:usize=spec.iter().map(|part|match part {
        SubgridLineNames::Names(_)=>1,
        SubgridLineNames::Repeat{count:Some(n),names}=>names.len().saturating_mul(*n as usize),
        _=>0,
    }).fold(0,usize::saturating_add);
    let mut result=Vec::with_capacity(count);
    for part in spec {
        match part {
            SubgridLineNames::Names(names)=>{if result.len()<count {result.push(names.clone());}},
            SubgridLineNames::Repeat{count:reps,names}=>{
                let repetitions=reps.map(|n|n as usize).unwrap_or_else(||count.saturating_sub(fixed)/names.len().max(1));
                for _ in 0..repetitions.min(count.saturating_sub(result.len())) {
                    for names in names {if result.len()<count {result.push(names.clone());}}
                }
            }
        }
    }
    result.resize_with(count,Vec::new);result
}

pub(super) fn tracks(b:&LayoutBox,rows:bool,avail:Option<f32>,gap:f32,cb:(Option<f32>,Option<f32>))->TrackList {
    let list=if rows {&b.style.grid_template_rows} else {&b.style.grid_template_columns};
    let Some(inherited)=shared(b,rows) else {return super::expand_tracks_for(&b.style,rows,list,avail,gap,cb);};
    let mut names=inherited.names.clone();
    let line_count=names.len();
    if let Some(TrackListItem::Subgrid{line_names})=list.first() {
        for (line,local) in names.iter_mut().zip(local_names(line_names,line_count)) {line.extend(local);}
    }
    let tracks=inherited.sizes.iter().zip(&inherited.collapsed).map(|(&size,&collapsed)|{
        let mut track=Track::new(Sizing::Fixed(size),Sizing::Fixed(size));
        track.base=if collapsed {0.} else {size};track.limit=Some(track.base);track.collapsed=collapsed;track
    }).collect();
    TrackList{tracks,names,css_names:Default::default(),named_areas:inherited.named_areas.clone(),inherited:Some(inherited)}
}

/// Grid2 §12.1's initial opposite-axis estimate uses definite maximum track
/// sizes, floored by definite minimums. Other tracks remain indefinite.
#[cfg(test)]
fn fixed_section(list:&TrackList,start:usize,end:usize,gap:f32,names:bool)->Option<AxisInheritance> {
    fixed_section_aligned(list,start,end,gap,names,None,ContentDistribution::FlexStart)
}
#[allow(clippy::too_many_arguments)]
pub(super) fn fixed_section_aligned(list:&TrackList,start:usize,end:usize,gap:f32,names:bool,available:Option<f32>,align:ContentDistribution)->Option<AxisInheritance> {
    if list.inherited.is_some() {
        let (positions,_)=positions(list,gap,None,ContentDistribution::FlexStart);
        return Some(section(list,&positions,start,end,gap,names));
    }
    let end=end.min(list.tracks.len());let start=start.min(end);
    if start==end||!list.tracks[start..end].iter().all(|t|matches!(t.max,Sizing::Fixed(_))) {return None;}
    let tracks=list.tracks.iter().cloned().map(|mut t| {
        t.base=match (t.min,t.max) {
            (Sizing::Fixed(min),Sizing::Fixed(max))=>min.max(max),
            (_,Sizing::Fixed(max))=>max,
            _=>0.,
        };
        if t.collapsed {t.base=0.;}t.limit=Some(t.base);t
    }).collect();
    let fixed=TrackList{tracks,names:list.names.clone(),css_names:list.css_names.clone(),named_areas:list.named_areas.clone(),inherited:None};
    let available=if list.tracks.iter().all(|t|matches!(t.max,Sizing::Fixed(_))) {available} else {None};
    let (positions,_)=positions(&fixed,gap,available,align);
    Some(section(&fixed,&positions,start,end,gap,names))
}

/// During contribution collection the span and line names are definite, but
/// intrinsic track sizes are not. Keep that placement geometry separate from
/// used geometry; grandchildren contribute directly without sizing this axis.
#[cfg(test)]
fn sizing_section(list:&TrackList,start:usize,end:usize,gap:f32,names:bool)->AxisInheritance {
    sizing_section_aligned(list,start,end,gap,names,None,ContentDistribution::FlexStart)
}
#[allow(clippy::too_many_arguments)]
pub(super) fn sizing_section_aligned(list:&TrackList,start:usize,end:usize,gap:f32,names:bool,available:Option<f32>,align:ContentDistribution)->AxisInheritance {
    let tracks=list.tracks.iter().cloned().map(|mut t| {
        t.base=match t.min {Sizing::Fixed(v)=>v,_=>0.};
        if t.collapsed {t.base=0.;}
        t
    }).collect();
    let probe=TrackList{tracks,names:list.names.clone(),css_names:list.css_names.clone(),named_areas:list.named_areas.clone(),inherited:list.inherited.clone()};
    let available=if list.tracks.iter().all(|t|matches!((t.min,t.max),(Sizing::Fixed(a),Sizing::Fixed(b)) if a==b)) {available} else {None};
    let (positions,_)=positions(&probe,gap,available,align);
    let mut source=section(&probe,&positions,start,end,gap,names);
    if let AxisInheritance::Tracks(axis)=&mut source {
        let definite=list.inherited.as_ref().map_or_else(||list.tracks[start..end].iter().all(|t|matches!((t.min,t.max),(Sizing::Fixed(a),Sizing::Fixed(b)) if a==b)),|parent|parent.definite);
        Arc::make_mut(axis).definite=definite;
    }
    source
}

pub(super) fn scope_reference(columns:&Option<AxisInheritance>,fallback:f32)->f32 {
    match columns {Some(AxisInheritance::Tracks(axis))=>if axis.definite {axis.extent()} else {0.},_=>fallback}
}

/// Keep the shipped indefinite completion only at the unsupported
/// inherited + orthogonal boundary while the standalone axis is indefinite.
/// A definite opposite inherited axis is not a definite standalone axis. A
/// genuine available size or aligned inheritance uses normal sizing.
/// Neither placement bases nor this compatibility result enter CompletedAxis.
pub(super) fn standalone_space(b:&LayoutBox,rows:bool,available:Option<f32>)->GridSpace {
    if let Some(size)=available {return GridSpace::Definite(size);}
    if shared(b,rows).is_none()&&shared(b,!rows).is_some_and(|axis|axis.crossed_axes) {
        if rows {GridSpace::LegacyIndefiniteRows} else {GridSpace::LegacyIndefinite}
    } else {GridSpace::MaxContent}
}

pub(super) fn known_block_size(b:&LayoutBox,reference:f32)->Option<f32> {
    if let Some(axis)=shared(b,true) {
        if axis.definite {return Some((axis.extent()-axis.inset_start-axis.inset_end).max(0.));}
    }
    let pb=b.style.padding.top.resolve_or_zero(reference)+b.style.padding.bottom.resolve_or_zero(reference)+b.style.border_width.top+b.style.border_width.bottom;
    crate::flex::resolve_size(b.style.height,None,b.style.box_sizing==rabbithole_style::BoxSizing::BorderBox,pb)
}

/// Preserve the inherited/hypothetical margin layer while resolving the
/// child's own percentage edges against its grid area's inline size.
pub(super) fn rebase_item(item:&GridItem,style:&ComputedStyle,old_reference:f32,new_reference:f32)->GridItem {
    let old=ItemEdges::new(style,old_reference);let mut result=*item;
    result.edges=ItemEdges::new(style,new_reference);
    result.edges.margin.left+=item.edges.margin.left-old.margin.left;
    result.edges.margin.right+=item.edges.margin.right-old.margin.right;
    result.edges.margin.top+=item.edges.margin.top-old.margin.top;
    result.edges.margin.bottom+=item.edges.margin.bottom-old.margin.bottom;
    result
}

pub(super) fn clamp_placement(pair:Result<(i32,i32),i32>,count:usize)->Result<(i32,i32),i32> {
    let n=count.max(1).min(i32::MAX as usize) as i32;
    match pair {
        Ok((start,end))=>{
            let start=start.clamp(0,n-1);
            Ok((start,end.clamp(start+1,n)))
        }
        Err(span)=>Err(span.clamp(1,n)),
    }
}

pub(super) fn positions(list:&TrackList,gap:f32,avail:Option<f32>,align:ContentDistribution)->(Vec<f32>,f32) {
    if let Some(inherited)=&list.inherited {
        return (inherited.starts.iter().map(|p|p-inherited.inset_start).collect(),inherited.extent()-inherited.inset_start-inherited.inset_end);
    }
    super::track_positions(&list.tracks,gap,avail,align)
}

/// Match the shared grid lines, applying the subgrid's own edge layer only
/// to items touching it. A non-normal child gap adjusts internal item edges.
pub(super) fn item_layer(tracks:&SharedTracks,start:usize,end:usize,gap:f32)->(f32,f32) {
    let before=if start==0 {tracks.inset_start} else {tracks.edge_before[start]+(gap-tracks.gap)*0.5};
    let after=if end==tracks.sizes.len() {tracks.inset_end} else {tracks.edge_after[end-1]+(gap-tracks.gap)*0.5};
    (before,after)
}

/// Block percentages use the local subgrid area. The inherited lines
/// and synthetic margins still govern alignment.
pub(super) fn item_block_basis(rows: &TrackList, start: usize, end: usize, gap: f32, area: f32) -> Option<f32> {
    let (before, after) = item_layer(rows.inherited.as_ref()?, start, end, gap);
    Some((area - before - after).max(0.0))
}

pub(super) fn item_edges(b:&LayoutBox,it:&mut GridItem,column_gap:f32,row_gap:f32) {
    for (rows,gap) in [(false,column_gap),(true,row_gap)] {
        let Some(tracks)=shared(b,rows) else {continue;};
        let (start,end)=if rows {it.area.row} else {it.area.col};
        let (before,after)=item_layer(&tracks,start as usize,end as usize,gap);
        if rows {it.edges.margin.top+=before;it.edges.margin.bottom+=after;}
        else if tracks.flipped {it.edges.margin.left+=after;it.edges.margin.right+=before;}
        else {it.edges.margin.left+=before;it.edges.margin.right+=after;}
    }
}

/// An auto-positioned item in a lanes subgrid receives the largest possible
/// contribution at each edge in every hypothetical placement (Grid3 §3.4.1).
pub(super) fn largest_automatic_layer(b:&LayoutBox,rows:bool,gap:f32,span:usize,positions:&[usize])->Option<(f32,f32)> {
    let tracks=shared(b,rows)?;
    let mut largest:Option<(f32,f32)>=None;
    for &start in positions {
        let (before,after)=item_layer(&tracks,start,(start+span).min(tracks.sizes.len()),gap);
        largest=Some(match largest {Some((left,right))=>(left.max(before),right.max(after)),None=>(before,after)});
    }
    largest
}

/// Carry the hypothetical item's edge layer into a nested subgrid too. Its
/// geometry still follows the shared lines; only these contribution layers
/// can differ from the actual placement used during final layout.
pub(super) fn item_layer_source(mut source:AxisInheritance,item:&GridItem,style:&ComputedStyle,rows:bool,reference:f32)->AxisInheritance {
    if let AxisInheritance::Tracks(axis)=&mut source {
        let edges=ItemEdges::new(style,reference);
        let (before,after)=if rows {(item.edges.margin.top-edges.margin.top,item.edges.margin.bottom-edges.margin.bottom)} else {(item.edges.margin.left-edges.margin.left,item.edges.margin.right-edges.margin.right)};
        if axis.inset_start!=before||axis.inset_end!=after {let axis=Arc::make_mut(axis);axis.inset_start=before;axis.inset_end=after;}
    }
    source
}

/// The rows of a standalone axis with a definite size, as known before the
/// columns are sized: flexible rows divide the free space (with empty
/// contents) and become fixed, so orthogonal items in them can be measured
/// against a definite area. Other rows keep their sizing functions.
pub(super) fn flexible_estimate(rows:&TrackList,block:Option<f32>,gap:f32)->Option<TrackList> {
    let block=block?;
    if rows.inherited.is_some()||!rows.tracks.iter().any(|t|t.is_flex()) {return None;}
    let mut estimate=rows.clone();
    size_tracks_with_space(&mut estimate.tracks,&[],GridSpace::Definite(block),gap,false);
    for t in &mut estimate.tracks {
        if t.is_flex() {let size=t.base;*t=Track::new(Sizing::Fixed(size),Sizing::Fixed(size));t.base=size;t.limit=Some(size);}
    }
    Some(estimate)
}

/// Shared-axis sizing and alignment are ignored, including automatic margins.
/// The subgrid's margin box must fill exactly the inherited grid area.
pub(super) fn stretch_item(b:&LayoutBox,it:&mut GridItem) {
    if shared(b,false).is_some() {
        it.justify=ItemAlign::Stretch;it.edges.auto.left=false;it.edges.auto.right=false;
    }
    if shared(b,true).is_some() {
        it.align=ItemAlign::Stretch;it.edges.auto.top=false;it.edges.auto.bottom=false;
    }
}

/// Items with identical spans affect track sizing only through the maximum
/// of each intrinsic contribution. Compact in place before walking another
/// subgrid level; hypothetical edge items must not duplicate exponentially.
pub(super) fn compact_contributions(items:&mut Vec<Contribution>) {
    items.sort_unstable_by_key(|c|(c.start,c.end,c.baseline.is_some()));
    let mut write=0;
    for read in 0..items.len() {
        let item=items[read];
        // Baseline-aligned items keep their own groups and shims.
        if write>0&&items[write-1].start==item.start&&items[write-1].end==item.end&&item.baseline.is_none()&&items[write-1].baseline.is_none() {
            items[write-1].min=items[write-1].min.max(item.min);
            items[write-1].max=items[write-1].max.max(item.max);
            items[write-1].minimum=items[write-1].minimum.max(item.minimum);
            items[write-1].auto_min&=item.auto_min;
        } else {items[write]=item;write+=1;}
    }
    items.truncate(write);
}

/// Grid3 §3.4.1 ignores a sub-item's placement when its own subgrid has an
/// automatic position in a lanes parent. The parent already copies the
/// subgrid at every possible start; cover every local position of this span.
pub(super) fn automatic_contributions(budget:&mut WorkBudget,items:Vec<Contribution>,count:usize)->Vec<Contribution> {
    let mut out=Vec::new();
    if count==0 {return out;}
    for item in items {
        let span=item.end.saturating_sub(item.start).max(1).min(count);
        let positions=count-span+1;budget.charge(positions);
        for start in 0..positions {out.push(Contribution{start,end:start+span,..item});}
    }
    compact_contributions(&mut out);out
}

/// Grid2 §9 edge placeholders account for the outer layer of a subgrid.
/// An occupied track may still need an empty placeholder when a negative
/// gap adjustment reduces the real item's contribution below that layer.
/// Keep separate edges on their own tracks, including for empty subgrids.
/// Only a single-track subgrid has both edges on the same track.
pub(super) fn empty_edge_contributions(b:&LayoutBox,rows:bool,_gap:f32,items:&mut Vec<Contribution>) {
    let Some(axis) = shared(b, rows).filter(|axis| !axis.sizes.is_empty()) else {
        compact_contributions(items);
        return;
    };
    let count = axis.sizes.len();
    let mut placeholder = |start, end, size: f32| {
        if size > 0.0 && !items.iter().any(|item| {
            item.start == start && item.end == end
                && item.minimum >= size && item.min >= size && item.max >= size
        }) {
            items.push(Contribution { start, end, min: size, max: size, auto_min: false, minimum: size, baseline: None });
        }
    };
    if count == 1 {
        placeholder(0, count, axis.inset_start + axis.inset_end);
    } else {
        placeholder(0, 1, axis.inset_start);
        placeholder(count - 1, count, axis.inset_end);
    }
    compact_contributions(items);
}

struct Saved {
    style:Rc<ComputedStyle>,columns:Option<AxisInheritance>,rows:Option<AxisInheritance>,
}
pub(super) fn invalidate(b:&mut LayoutBox) {
    b.intrinsic_cache=None;b.flex_content_cache=None;b.flex_measure=None;b.layout_cache=None;b.reused_layout=false;
    for child in &mut b.children {invalidate(child);}
}
fn inset(source:Option<AxisInheritance>,before:f32,after:f32)->Option<AxisInheritance> {
    source.map(|source|match source {
        AxisInheritance::Tracks(tracks) => {
            let mut tracks = (*tracks).clone();
            let (start, end) = if tracks.flipped { (after, before) } else { (before, after) };
            tracks.inset_start += start;
            tracks.inset_end += end;
            AxisInheritance::Tracks(Arc::new(tracks))
        }
        AxisInheritance::Stacking=>AxisInheritance::Stacking,
    })
}
fn install(b:&mut LayoutBox,columns:Option<AxisInheritance>,rows:Option<AxisInheritance>,reference:f32,saved:&mut Vec<Saved>) {
    let (use_columns,use_rows)=requests(b);
    let edges=ItemEdges::new(&b.style,reference);
    // Number inherited inline lines in the local writing mode, after any
    // wrapper has mapped the parent's block tracks into local columns.
    let columns = match columns {
        Some(AxisInheritance::Tracks(tracks))
            if use_columns && !b.wm_wrapper && b.style.direction == rabbithole_style::Direction::Rtl
                && !tracks.flipped =>
        {
            let mut tracks = tracks.reversed();
            tracks.flipped = true;
            Some(AxisInheritance::Tracks(Arc::new(tracks)))
        }
        other => other,
    };
    let columns=if use_columns {inset(columns,edges.margin.left+b.style.padding.left.resolve_or_zero(reference)+b.style.border_width.left,edges.margin.right+b.style.padding.right.resolve_or_zero(reference)+b.style.border_width.right)} else {None};
    let rows=if use_rows {inset(rows,edges.margin.top+b.style.padding.top.resolve_or_zero(reference)+b.style.border_width.top,edges.margin.bottom+b.style.padding.bottom.resolve_or_zero(reference)+b.style.border_width.bottom)} else {None};
    saved.push(Saved{style:b.style.clone(),columns:b.grid_columns.clone(),rows:b.grid_rows.clone()});
    b.grid_columns=columns.clone();b.grid_rows=rows.clone();
    let mut style=(*b.style).clone();
    let resolve=|value:Length|if value.is_auto() {Length::Auto} else {Length::Px(value.resolve_or_zero(reference))};
    style.margin=rabbithole_style::Edges{left:resolve(style.margin.left),right:resolve(style.margin.right),top:resolve(style.margin.top),bottom:resolve(style.margin.bottom)};
    style.padding=rabbithole_style::Edges{left:Length::Px(style.padding.left.resolve_or_zero(reference)),right:Length::Px(style.padding.right.resolve_or_zero(reference)),top:Length::Px(style.padding.top.resolve_or_zero(reference)),bottom:Length::Px(style.padding.bottom.resolve_or_zero(reference))};
    if matches!(columns.as_ref(),Some(AxisInheritance::Tracks(_))) {style.width=Length::Auto;style.min_width=Length::ZERO;style.max_width=Length::Auto;}
    if matches!(rows.as_ref(),Some(AxisInheritance::Tracks(_))) {style.height=Length::Auto;style.min_height=Length::ZERO;style.max_height=Length::Auto;}
    b.style=Rc::new(style);
    if b.wm_wrapper {
        let (columns,rows)=through_wrapper(columns,rows,b.wm_kind);
        if let Some(inner)=b.children.first_mut() {install(inner,columns,rows,reference,saved);}
    }
}
fn restore(b:&mut LayoutBox,saved:&mut impl Iterator<Item=Saved>) {
    let Some(old)=saved.next() else {return;};b.style=old.style;b.grid_columns=old.columns;b.grid_rows=old.rows;
    if b.wm_wrapper {if let Some(inner)=b.children.first_mut() {restore(inner,saved);}}
}

struct Scope<'b> {
    node:&'b mut LayoutBox,
    saved:Vec<Saved>,
}
impl<'b> Scope<'b> {
    fn new(node:&'b mut LayoutBox,columns:Option<AxisInheritance>,rows:Option<AxisInheritance>,reference:f32)->Self {
        let mut scope=Self{node,saved:Vec::new()};
        invalidate(scope.node);
        install(scope.node,columns,rows,reference,&mut scope.saved);
        scope
    }
}
impl Drop for Scope<'_> {
    fn drop(&mut self) {
        restore(self.node,&mut self.saved.drain(..));
        invalidate(self.node);
    }
}

impl<'a> Layouter<'a> {
    pub(super) fn with_subgrid<R>(&mut self,b:&mut LayoutBox,columns:Option<AxisInheritance>,rows:Option<AxisInheritance>,reference:f32,body:impl FnOnce(&mut Self,&mut LayoutBox)->R)->R {
        let (column_request,row_request)=requests(b);
        if (!column_request||columns.is_none())&&(!row_request||rows.is_none()) {return body(self,b);}
        let reference=scope_reference(&columns,reference);
        let mut layers=1usize;let mut node=&*b;
        while node.wm_wrapper {let Some(inner)=node.children.first() else {break;};layers=layers.saturating_add(1);node=inner;}
        self.grid_work.charge(source_work(&columns).saturating_add(source_work(&rows)).saturating_mul(layers.saturating_mul(2)));
        self.grid_work.subtree(b);
        let scope=Scope::new(b,columns,rows,reference);
        body(self,&mut *scope.node)
    }

    /// Contributions in the requested axis, in this box's local grid lines.
    /// The caller has supplied only placement geometry for that axis. Its
    /// descendants, rather than the subgrid's preferred size, size the parent.
    pub(super) fn subgrid_axis_contributions(&mut self,b:&mut LayoutBox,rows:bool,geometry:GridGeometry,phase:MeasurePhase)->Vec<Contribution> {
        let _probe = self.grid_publication.probe_grid();
        let _depth=self.grid_work.enter(b.children.len().saturating_add(1));
        if b.wm_wrapper {
            let swaps_axes = b.wm_kind != WmKind::Flip;
            let reverse = wrapper_reverses_axis(rows, b.wm_kind);
            let count=shared(b,rows).map_or(0,|axis|axis.sizes.len());
            let outer_inline = geometry.inline.unwrap_or(0.0);
            let block_margins = b.style.margin.top.resolve_or_zero(outer_inline) + b.style.margin.bottom.resolve_or_zero(outer_inline);
            let Some(inner)=b.children.first_mut() else {return Vec::new();};
            let inner_inline = match shared(inner, false) {
                Some(axis) => axis.definite.then(|| (axis.extent() - axis.inset_start - axis.inset_end).max(0.0)),
                None if !swaps_axes => geometry.inline,
                None => {
                    let available = (self.orthogonal_inline_bound(&inner.style, geometry.block) - block_margins).max(0.0);
                    self.fit_wrapped_row_subgrid_inline(inner, available)
                }
            };
            let inner_geometry = GridGeometry { inline: inner_inline, block: if swaps_axes { None } else { geometry.block } };
            let mut result=self.subgrid_axis_contributions(inner,rows ^ swaps_axes,inner_geometry,phase);
            if reverse {reverse_contributions(&mut result, count);}
            return result;
        }
        let inline_size = geometry.inline;
        let flipped=(!rows).then(||shared(b,false)).flatten().filter(|t|t.flipped).map(|t|t.sizes.len());
        if b.style.grid_lanes||inherits_stacking(b) {
            let mut result = self.lane_axis_contributions(b, rows, inline_size, phase);
            if let Some(count) = flipped { reverse_contributions(&mut result, count); }
            return result;
        }
        let style=b.style.clone();
        let col_gap=gap(b,false,inline_size.unwrap_or(0.));
        let block=geometry.block.or_else(|| known_block_size(b,inline_size.unwrap_or(0.)));
        let row_gap=gap(b,true,block.unwrap_or(0.));
        let geometry=GridGeometry{inline:inline_size,block};
        let (items,mut cols,row_tracks)=self.place_items(b,&style,inline_size,block,col_gap,row_gap,0.,0.);
        let mut result=if !rows {
            let estimate=flexible_estimate(&row_tracks,block,row_gap);
            self.projected_columns(b,&items,&cols,Some(estimate.as_ref().unwrap_or(&row_tracks)),col_gap,row_gap,inline_size.unwrap_or(0.),geometry,phase)
        } else {
            if cols.inherited.is_none() {
                let contributions=self.projected_columns(b,&items,&cols,Some(&row_tracks),col_gap,row_gap,inline_size.unwrap_or(0.),geometry,phase);
                let space=standalone_space(b,false,inline_size);
                size_tracks_with_space(&mut cols.tracks,&contributions,space,col_gap,false);
            }
            let (positions,_)=positions(&cols,col_gap,inline_size,style.justify_content);
            self.projected_rows(b,&items,&row_tracks,&cols,&positions,col_gap,row_gap,inline_size.unwrap_or(0.),block,phase)
        };
        empty_edge_contributions(b,rows,if rows {row_gap} else {col_gap},&mut result);
        // Back into the parent's line order.
        if let Some(count)=flipped {reverse_contributions(&mut result, count);}
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flex::ItemEdges;
    use crate::tree::BoxKind;
    use rabbithole_style::{Edges,ItemAlign};

    fn parent()->TrackList {
        let tracks=[100.,150.].into_iter().map(|size|{let mut t=Track::new(Sizing::Fixed(size),Sizing::Fixed(size));t.base=size;t.limit=Some(size);t}).collect();
        TrackList{tracks,names:vec![vec!["first".into()],vec!["middle".into()],vec!["last".into()]],css_names:Default::default(),named_areas:None,inherited:None}
    }

    #[test]
    fn section_clips_named_areas_and_preserves_explicit_name_scope() {
        let mut parent = parent();
        parent.names[0].push("manual-start".to_owned());
        parent.names[2].push("manual-end".to_owned());
        parent.add_named_area(Arc::from("overlap"), 0, 2);
        parent.add_named_area(Arc::from("disjoint"), 0, 1);
        let AxisInheritance::Tracks(section) = section(&parent, &[0., 150.], 1, 2, 50., true) else {
            panic!("missing shared tracks");
        };
        assert_eq!(section.names[0], ["middle", "overlap-start"]);
        assert_eq!(section.names[1], ["last", "manual-end", "overlap-end"]);
        let areas = section.named_areas.as_ref().unwrap();
        assert_eq!(areas.len(), 1);
        assert_eq!(areas[0].lines, [0, 1]);
    }
    fn child()->LayoutBox {
        let mut style=ComputedStyle::initial();
        style.grid_template_columns=vec![TrackListItem::Subgrid{line_names:vec![]}];
        style.margin=Edges::all(Length::Px(2.));style.padding=Edges::all(Length::Px(5.));style.border_width=Edges::all(3.);
        let mut b=LayoutBox::new(BoxKind::Block,None,Rc::new(style));b.formatting=Formatting::Grid;b
    }
    fn item(start:i32,end:i32)->GridItem {
        GridItem{idx:0,area:super::super::Area{col:(start,end),row:(0,1)},edges:ItemEdges::new(&ComputedStyle::initial(),0.),justify:ItemAlign::Stretch,align:ItemAlign::Stretch,column_names:true,row_names:true,parent_lanes_auto:false,safe:(false,false)}
    }

    #[test]
    fn inherited_positions_keep_parent_lines_and_edge_layers_separate() {
        let parent=parent();let mut b=child();let mut saved=Vec::new();
        install(&mut b,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        let list=tracks(&b,false,None,50.,(None,None));
        assert_eq!(positions(&list,50.,None,ContentDistribution::Center).0,[-10.,140.]);
        assert_eq!(gap(&b,false,300.),50.);
        let mut first=item(0,1);let mut last=item(1,2);
        item_edges(&b,&mut first,50.,0.);item_edges(&b,&mut last,50.,0.);
        assert_eq!((first.edges.margin.left,first.edges.margin.right),(10.,0.));
        assert_eq!((last.edges.margin.left,last.edges.margin.right),(0.,10.));
    }

    #[test]
    fn an_explicit_gap_adjusts_internal_edges_without_moving_grid_lines() {
        let parent=parent();let mut b=child();let mut style=(*b.style).clone();
        style.column_gap=Length::Px(25.);style.column_gap_normal=false;b.style=Rc::new(style);
        let mut saved=Vec::new();install(&mut b,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        assert_eq!(gap(&b,false,300.),25.);
        let mut first=item(0,1);let mut last=item(1,2);
        item_edges(&b,&mut first,25.,0.);item_edges(&b,&mut last,25.,0.);
        assert_eq!((first.edges.margin.left,first.edges.margin.right),(10.,-12.5));
        assert_eq!((last.edges.margin.left,last.edges.margin.right),(-12.5,10.));
        assert_eq!(positions(&tracks(&b,false,None,25.,(None,None)),25.,None,ContentDistribution::Stretch).0,[-10.,140.]);
    }

    #[test]
    fn oversized_edges_do_not_truncate_parent_track_advance() {
        let parent=parent();let mut b=child();let mut style=(*b.style).clone();style.padding.left=Length::Px(155.);b.style=Rc::new(style);
        let mut saved=Vec::new();install(&mut b,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        assert_eq!(positions(&tracks(&b,false,None,50.,(None,None)),50.,None,ContentDistribution::FlexStart).0,[-160.,-10.]);
    }

    #[test]
    fn orthogonal_mapping_reverses_only_the_axis_with_negative_orientation() {
        let parent=parent();let source=section(&parent,&[0.,150.],0,2,50.,true);
        let (columns,rows)=through_wrapper(Some(source.clone()),None,WmKind::Cw);
        assert!(columns.is_none());
        let Some(AxisInheritance::Tracks(rows))=rows else {panic!("missing mapped rows")};
        assert_eq!(rows.sizes,[150.,100.]);assert_eq!(rows.starts,[0.,200.]);
        assert_eq!(rows.names[0],["last"]);
        let (_,rows)=through_wrapper(Some(source),None,WmKind::Reflect);
        let Some(AxisInheritance::Tracks(rows))=rows else {panic!("missing mapped rows")};
        assert_eq!(rows.sizes,[100.,150.]);assert_eq!(rows.starts,[0.,150.]);
    }

    #[test]
    fn block_axis_reversal_keeps_subgrid_requests_and_inline_tracks() {
        let parent = parent();
        let source = section(&parent, &[0.0, 150.0], 0, 2, 50.0, true);
        let (columns, rows) = through_wrapper(Some(source.clone()), Some(source), WmKind::Flip);
        let Some(AxisInheritance::Tracks(columns)) = columns else { panic!("missing columns") };
        let Some(AxisInheritance::Tracks(rows)) = rows else { panic!("missing rows") };
        assert_eq!(columns.sizes, [100.0, 150.0]);
        assert_eq!(rows.sizes, [150.0, 100.0]);
        assert_eq!(rows.starts, [0.0, 200.0]);
        assert_eq!(rows.names[0], ["last"]);
        assert!(!columns.crossed_axes && !rows.crossed_axes);

        let mut wrapper = LayoutBox::new(BoxKind::Block, None, Rc::new(ComputedStyle::initial()));
        wrapper.wm_wrapper = true;
        wrapper.wm_kind = WmKind::Flip;
        wrapper.children.push(child());
        assert_eq!(requests(&wrapper), (true, false));
        assert_eq!(automatic_span(&wrapper, false), Some(1));
        assert_eq!(automatic_span(&wrapper, true), None);
    }

    #[test]
    fn legacy_completion_requires_indefinite_standalone_axis_across_writing_modes() {
        let unresolved=TrackList{tracks:vec![Track::new(Sizing::Auto,Sizing::Auto)],names:vec![vec![],vec![]],css_names:Default::default(),named_areas:None,inherited:None};
        let source=sizing_section(&unresolved,0,1,0.,true);
        let mut b=child();
        b.grid_rows=Some(source.clone());
        assert_eq!(standalone_space(&b,false,None),GridSpace::MaxContent,"aligned inherited axis");
        for kind in [WmKind::Cw,WmKind::Ccw,WmKind::Reflect] {
            let (_,mapped)=through_wrapper(Some(source.clone()),None,kind);
            b.grid_rows=mapped;
            assert_eq!(standalone_space(&b,false,None),GridSpace::LegacyIndefinite);
            assert_eq!(standalone_space(&b,false,Some(0.)),GridSpace::Definite(0.));
            assert_eq!(standalone_space(&b,false,Some(130.)),GridSpace::Definite(130.));
            assert_eq!(standalone_space(&b,true,None),GridSpace::MaxContent,"the inherited axis itself is not standalone");
            // Propagation through another subgrid retains the source state.
            let nested=tracks(&b,true,None,0.,(None,None));
            let (starts,_)=positions(&nested,0.,None,ContentDistribution::FlexStart);
            let nested=section(&nested,&starts,0,1,0.,true);
            b.grid_rows=Some(nested);
            assert_eq!(standalone_space(&b,false,None),GridSpace::LegacyIndefinite);
            let (aligned,_)=through_wrapper(None,b.grid_rows.take(),kind);
            b.grid_columns=aligned;
            assert_eq!(standalone_space(&b,true,None),GridSpace::MaxContent,"two crossings restore the original axes");
            b.grid_columns=None;
            // Used opposite-axis geometry does not resolve this axis. Final
            // layout invokes intrinsic sizing again inside this scope.
            let used=parent();let used=section(&used,&[0.,150.],0,2,50.,true);
            let (_,completed)=through_wrapper(Some(used),None,kind);
            b.grid_rows=completed;
            assert!(shared(&b,true).unwrap().definite,"percentage geometry remains definite");
            assert_eq!(standalone_space(&b,false,None),GridSpace::LegacyIndefinite);
            assert_eq!(standalone_space(&b,false,Some(130.)),GridSpace::Definite(130.));
        }
        b.grid_rows=None;
        assert_eq!(standalone_space(&b,false,None),GridSpace::MaxContent,"no inherited source");
    }

    #[test]
    fn used_orthogonal_rows_do_not_remaximize_a_standalone_shrink_to_fit_width() {
        use crate::block::{Cb,WidthMode};
        use crate::float::Bfc;
        use std::collections::HashMap;
        fn find_mut(node:&mut LayoutBox,id:usize)->Option<&mut LayoutBox> {
            if node.node==Some(id)&&node.kind!=BoxKind::Text {return Some(node);}
            node.children.iter_mut().find_map(|child|find_mut(child,id))
        }
        let doc=rabbithole_html::parse("<!doctype html><div id=probe><i></i><div id=wrapping><b></b> <b></b></div></div>");
        let sheets=[rabbithole_css::parse_stylesheet("*{font-size:0;line-height:0;margin:0;padding:0}#probe{display:grid;grid-template-columns:100px auto;grid-template-rows:subgrid}i{height:10px}b{display:inline-block;width:20px;height:10px;vertical-align:top}")];
        let styles=rabbithole_style::style_tree(&doc,&sheets,&rabbithole_css::MediaEnv{width:800.,height:600.,screen:true,scripting:true});
        let fonts=rabbithole_gfx::FontContext::new();let images=HashMap::new();let backgrounds=HashMap::new();let scrolls=HashMap::new();
        let ctx=crate::LayoutContext{doc:&doc,styles:&styles,fonts:&fonts,images:&images,background_images:&backgrounds,scroll_offsets:&scrolls,viewport_width:800.,viewport_height:600.,page_scroll:(0.,0.)};
        let mut root=crate::build::Builder::new(&ctx,None).build_root();
        let probe=find_mut(&mut root,doc.element_by_id("probe").unwrap()).unwrap();
        let mut tracks=TrackList{tracks:vec![Track::new(Sizing::Fixed(20.),Sizing::Fixed(20.))],names:vec![vec![],vec![]],css_names:Default::default(),named_areas:None,inherited:None};
        tracks.tracks[0].base=20.;
        // This is the real final-layout producer: section(), not the
        // placement-only sizing_section(). Its opposite axis is definite.
        let used=section(&tracks,&[0.],0,1,0.,true);
        let (_,rows)=through_wrapper(Some(used),None,WmKind::Reflect);
        let mut layouter=Layouter::new(&ctx);
        layouter.with_subgrid(probe,None,rows,500.,|this,probe| {
            assert!(shared(probe,true).unwrap().definite);
            let (min,max)=this.intrinsic(probe);
            assert_eq!((min,max),(120.,120.));
            this.layout_block(probe,&Cb{x:0.,width:500.,height:None},0.,&mut Bfc::new(),WidthMode::ShrinkToFit);
            assert_eq!(probe.rect.w,120.);
            let wrapping=find_mut(probe,doc.element_by_id("wrapping").unwrap()).unwrap();
            assert_eq!(wrapping.rect.w,20.);
            assert_eq!(wrapping.rect.h,20.);
            // A real standalone allocation still controls used layout;
            // knowing the opposite inherited extent cannot replace it.
            this.layout_block(probe,&Cb{x:0.,width:130.,height:None},0.,&mut Bfc::new(),WidthMode::Fixed(130.));
            assert_eq!(probe.rect.w,130.);
            assert_eq!(find_mut(probe,doc.element_by_id("wrapping").unwrap()).unwrap().rect.w,30.);
        });
    }

    #[test]
    fn scoped_inheritance_preserves_computed_requests_and_restores_styles() {
        let mut b=child();let original=b.style.clone();let parent=parent();let mut saved=Vec::new();
        install(&mut b,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        assert!(matches!(b.style.grid_template_columns[0],TrackListItem::Subgrid{..}));
        assert!(b.grid_columns.is_some());
        restore(&mut b,&mut saved.into_iter());
        assert!(Rc::ptr_eq(&original,&b.style));assert!(b.grid_columns.is_none());
        assert_eq!(local_names(&[SubgridLineNames::Repeat{count:Some(1000000),names:vec![vec!["x".into()]]}],3).len(),3);
    }

    #[test]
    fn placements_are_clamped_to_shared_lines_without_implicit_tracks() {
        assert_eq!(clamp_placement(Ok((-9,-2)),2),Ok((0,1)));
        assert_eq!(clamp_placement(Ok((1,30)),2),Ok((1,2)));
        assert_eq!(clamp_placement(Ok((40,50)),2),Ok((1,2)));
        assert_eq!(clamp_placement(Err(12),2),Err(2));
    }

    #[test]
    fn nested_sections_carry_the_ancestor_edge_layer_once() {
        let parent=parent();let mut outer=child();let mut saved=Vec::new();
        install(&mut outer,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        let inherited=tracks(&outer,false,None,50.,(None,None));
        let (positions,_)=positions(&inherited,50.,None,ContentDistribution::Center);
        let nested=section(&inherited,&positions,0,2,50.,true);
        let mut inner=child();let mut saved=Vec::new();install(&mut inner,Some(nested),None,300.,&mut saved);
        let axis=shared(&inner,false).unwrap();assert_eq!(axis.inset_start,20.);assert_eq!(axis.inset_end,20.);
        let mut first=item(0,1);item_edges(&inner,&mut first,50.,0.);assert_eq!(first.edges.margin.left,20.);
    }

    #[test]
    fn initial_cross_axis_estimate_uses_the_definite_maximum() {
        let list=TrackList{tracks:vec![Track::new(Sizing::Fixed(10.),Sizing::Fixed(100.)),Track::new(Sizing::Auto,Sizing::Auto)],names:vec![vec![],vec![],vec![]],css_names:Default::default(),named_areas:None,inherited:None};
        let Some(AxisInheritance::Tracks(axis))=fixed_section(&list,0,1,0.,true) else {panic!("missing definite maximum")};
        assert_eq!(axis.sizes,[100.]);
        assert!(fixed_section(&list,0,2,0.,true).is_none());
    }

    #[test]
    fn nested_normal_gap_keeps_ancestor_internal_adjustments() {
        let parent=parent();let mut outer=child();let mut style=(*outer.style).clone();
        style.column_gap=Length::Px(20.);style.column_gap_normal=false;outer.style=Rc::new(style);
        let mut saved=Vec::new();install(&mut outer,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        let list=tracks(&outer,false,None,20.,(None,None));let (positions,_)=positions(&list,20.,None,ContentDistribution::Center);
        let mut inner=child();let mut saved=Vec::new();install(&mut inner,Some(section(&list,&positions,0,2,20.,true)),None,300.,&mut saved);
        assert_eq!(gap(&inner,false,300.),20.);
        let mut first=item(0,1);let mut last=item(1,2);item_edges(&inner,&mut first,20.,0.);item_edges(&inner,&mut last,20.,0.);
        assert_eq!(first.edges.margin.right,-15.);assert_eq!(last.edges.margin.left,-15.);
        let mut first=item(0,1);item_edges(&inner,&mut first,35.,0.);assert_eq!(first.edges.margin.right,-7.5);
    }

    #[test]
    fn empty_subgrids_contribute_to_each_edge_track() {
        let parent=parent();let mut b=child();let mut saved=Vec::new();
        install(&mut b,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        let mut items=vec![];empty_edge_contributions(&b,false,50.,&mut items);
        assert_eq!(items,[
            Contribution{start:0,end:1,min:10.,max:10.,auto_min:false,minimum:10.,baseline:None},
            Contribution{start:1,end:2,min:10.,max:10.,auto_min:false,minimum:10.,baseline:None},
        ]);
    }

    #[test]
    fn an_empty_edge_track_gets_a_placeholder_with_only_the_edge_layer() {
        let parent=parent();let mut b=child();let mut saved=Vec::new();
        install(&mut b,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        let real=Contribution{start:1,end:2,min:30.,max:50.,auto_min:false,minimum:30.,baseline:None};let mut items=vec![real];
        empty_edge_contributions(&b,false,50.,&mut items);
        assert_eq!(items,[Contribution{start:0,end:1,min:10.,max:10.,auto_min:false,minimum:10.,baseline:None},real]);
    }

    #[test]
    fn virtual_items_with_the_same_span_keep_both_independent_maxima() {
        let mut items=vec![Contribution{start:1,end:3,min:10.,max:100.,auto_min:false,minimum:10.,baseline:None},Contribution{start:0,end:1,min:5.,max:5.,auto_min:false,minimum:5.,baseline:None},Contribution{start:1,end:3,min:20.,max:50.,auto_min:false,minimum:20.,baseline:None}];
        compact_contributions(&mut items);
        assert_eq!(items,[Contribution{start:0,end:1,min:5.,max:5.,auto_min:false,minimum:5.,baseline:None},Contribution{start:1,end:3,min:20.,max:100.,auto_min:false,minimum:20.,baseline:None}]);
    }

    #[test]
    fn scoped_styles_are_restored_when_measurement_unwinds() {
        let parent=parent();let mut b=child();let original=b.style.clone();
        let source=section(&parent,&[0.,150.],0,2,50.,true);
        let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let scope=Scope::new(&mut b,Some(source),None,300.);
            assert!(scope.node.grid_columns.is_some());
            panic!("simulated measurement failure");
        }));
        assert!(result.is_err());assert!(Rc::ptr_eq(&original,&b.style));assert!(b.grid_columns.is_none());
    }

    #[test]
    fn work_budget_is_cumulative_and_failed_charges_do_not_wrap() {
        let mut budget=WorkBudget{remaining:3,depth:None};
        budget.charge(2);
        for work in [2,usize::MAX] {
            let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||budget.charge(work)));
            assert!(result.is_err());assert_eq!(budget.remaining,1);
        }
        budget.charge(1);assert_eq!(budget.remaining,0);
    }

    #[test]
    fn recursion_budget_is_restored_by_guards_and_separate_layouts_are_fresh() {
        let mut budget=WorkBudget::default();
        let guards:Vec<_>=(0..128).map(|_|budget.enter(1)).collect();
        let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||budget.enter(1)));
        assert!(result.is_err());assert_eq!(budget.depth.as_ref().unwrap().get(),128);
        drop(guards);assert_eq!(budget.depth.as_ref().unwrap().get(),0);
        drop(budget.enter(1));assert_eq!(budget.depth.as_ref().unwrap().get(),0);
        let fresh=WorkBudget::default();assert_eq!(fresh.remaining,1_000_000);assert!(fresh.depth.is_none());
    }

    #[test]
    fn automatic_parent_positions_ignore_the_subitems_local_placement() {
        let mut budget=WorkBudget::default();
        let out=automatic_contributions(&mut budget,vec![Contribution{start:1,end:2,min:40.,max:40.,auto_min:false,minimum:40.,baseline:None}],2);
        assert_eq!(out,[Contribution{start:0,end:1,min:40.,max:40.,auto_min:false,minimum:40.,baseline:None},Contribution{start:1,end:2,min:40.,max:40.,auto_min:false,minimum:40.,baseline:None}]);
    }

    #[test]
    fn automatic_spans_count_compact_line_groups_without_expanding_repeats() {
        let mut b=child();let mut style=(*b.style).clone();
        style.grid_template_columns=vec![TrackListItem::Subgrid{line_names:vec![SubgridLineNames::Names(vec!["a".into()]),SubgridLineNames::Repeat{count:Some(2),names:vec![vec!["b".into()]]}]}];
        b.style=Rc::new(style);assert_eq!(automatic_span(&b,false),Some(2));
        let mut style=(*b.style).clone();style.grid_template_columns=vec![TrackListItem::Subgrid{line_names:vec![SubgridLineNames::Repeat{count:Some(1_000_000),names:vec![vec![]]}]}];
        b.style=Rc::new(style);assert_eq!(automatic_span(&b,false),Some(999_999));
    }

    #[test]
    fn automatic_items_keep_the_largest_edge_layer_in_every_position() {
        let parent=parent();let mut b=child();let mut saved=Vec::new();
        install(&mut b,Some(section(&parent,&[0.,150.],0,2,50.,true)),None,300.,&mut saved);
        assert_eq!(largest_automatic_layer(&b,false,50.,1,&[0,1]),Some((10.,10.)));
        let list=tracks(&b,false,None,50.,(None,None));let mut hypothetical=item(1,2);
        hypothetical.edges.margin.left=10.;hypothetical.edges.margin.right=10.;
        let source=sizing_section(&list,1,2,50.,true);
        let AxisInheritance::Tracks(axis)=item_layer_source(source,&hypothetical,&ComputedStyle::initial(),false,0.) else {panic!("missing source")};
        assert_eq!((axis.inset_start,axis.inset_end),(10.,10.));
    }

    #[test]
    fn placement_only_tracks_do_not_resolve_percentage_edges() {
        let list=TrackList{tracks:vec![Track::new(Sizing::Fixed(10.),Sizing::Auto)],names:vec![vec![],vec![]],css_names:Default::default(),named_areas:None,inherited:None};
        let source=Some(sizing_section(&list,0,1,0.,true));assert_eq!(scope_reference(&source,300.),0.);
        let list=parent();let source=Some(sizing_section(&list,0,1,50.,true));assert_eq!(scope_reference(&source,300.),100.);
    }

    #[test]
    fn percentage_edges_are_resolved_once_in_the_area_space_and_restored() {
        let parent=parent();let mut b=child();let mut style=(*b.style).clone();
        style.margin=rabbithole_style::Edges::all(Length::ZERO);style.border_width=rabbithole_style::Edges::all(0.);style.padding=rabbithole_style::Edges::all(Length::Percent(10.));b.style=Rc::new(style);
        let original=b.style.clone();
        {
            let scope=Scope::new(&mut b,Some(section(&parent,&[0.,150.],0,1,50.,true)),None,100.);
            assert_eq!(scope.node.style.padding.left,Length::Px(10.));
            assert_eq!(shared(scope.node,false).unwrap().inset_start,10.);
        }
        assert!(Rc::ptr_eq(&original,&b.style));assert_eq!(b.style.padding.left,Length::Percent(10.));
    }

    #[test]
    fn rebasing_percentage_edges_preserves_the_inherited_margin_layer() {
        let mut style=ComputedStyle::initial();style.margin.left=Length::Percent(10.);style.padding.left=Length::Percent(10.);
        let mut item=item(0,1);item.edges=ItemEdges::new(&style,300.);item.edges.margin.left+=7.;
        let item=rebase_item(&item,&style,300.,100.);assert_eq!(item.edges.margin.left,17.);assert_eq!(item.edges.pb_h,10.);
    }

    #[test]
    fn initial_and_used_geometry_keep_definite_distributed_gaps() {
        let tracks=vec![Track::new(Sizing::Fixed(50.),Sizing::Fixed(50.));2];
        let mut list=TrackList{tracks,names:vec![vec![],vec![],vec![]],css_names:Default::default(),named_areas:None,inherited:None};
        let Some(AxisInheritance::Tracks(initial))=fixed_section_aligned(&list,0,2,0.,true,Some(300.),ContentDistribution::SpaceBetween) else {panic!("missing initial geometry")};
        assert_eq!(initial.starts,[0.,250.]);assert_eq!(initial.extent(),300.);
        let AxisInheritance::Tracks(sizing)=sizing_section_aligned(&list,0,2,0.,true,Some(300.),ContentDistribution::SpaceBetween) else {panic!("missing sizing geometry")};
        assert_eq!(sizing.starts,[0.,250.]);
        for track in &mut list.tracks {track.base=50.;track.limit=Some(50.);}
        let (used,_)=positions(&list,0.,Some(300.),ContentDistribution::SpaceBetween);
        let AxisInheritance::Tracks(used)=section(&list,&used,0,2,0.,true) else {panic!("missing used geometry")};
        assert_eq!(used.starts,initial.starts);assert_eq!(used.extent(),300.);
    }

    #[test]
    fn an_indefinite_track_outside_the_span_prevents_initial_distribution() {
        let list=TrackList{tracks:vec![Track::new(Sizing::Fixed(50.),Sizing::Fixed(50.)),Track::new(Sizing::Fixed(50.),Sizing::Fixed(50.)),Track::new(Sizing::Auto,Sizing::Auto)],names:vec![vec![],vec![],vec![],vec![]],css_names:Default::default(),named_areas:None,inherited:None};
        let Some(AxisInheritance::Tracks(initial))=fixed_section_aligned(&list,0,2,0.,true,Some(300.),ContentDistribution::SpaceBetween) else {panic!("missing fixed section")};
        assert_eq!(initial.starts,[0.,50.]);assert_eq!(initial.extent(),100.);
    }

    #[test]
    fn subtree_invalidations_are_charged_before_temporary_styles_are_installed() {
        let mut b=child();let original=b.style.clone();
        b.children.push(LayoutBox::new(BoxKind::Block,None,original.clone()));
        b.children.push(LayoutBox::new(BoxKind::Block,None,original.clone()));
        let mut budget=WorkBudget{remaining:8,depth:None};
        let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||budget.subtree(&b)));
        assert!(result.is_err());assert_eq!(budget.remaining,5);assert!(Rc::ptr_eq(&original,&b.style));assert!(b.grid_columns.is_none());
    }

    #[test]
    fn track_copy_work_is_reserved_before_cloning_placement_lists() {
        let list=parent();let mut budget=WorkBudget{remaining:15,depth:None};
        let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||budget.tracks(&list)));
        assert!(result.is_err());assert_eq!(budget.remaining,15);
    }

    #[test]
    fn ordinary_sizing_and_projection_share_depth_and_restore_it_on_unwind() {
        let mut budget=WorkBudget::default();
        let projection=budget.enter(1);
        let depth=budget.depth.as_ref().unwrap().clone();assert_eq!(depth.get(),1);
        let failure=std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ordinary=budget.enter_sizing_operation();assert_eq!(depth.get(),2);
            panic!("intentional sizing-operation unwind");
        }));
        assert!(failure.is_err());assert_eq!(depth.get(),1);
        drop(projection);assert_eq!(depth.get(),0);
    }
}
