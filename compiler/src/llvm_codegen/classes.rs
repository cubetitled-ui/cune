use super::*;

impl LlvmCodegen {
    pub(super) fn emit_enum_helpers(&mut self, e: &EnumDecl) {
        let mut s = String::new();
        let _ = writeln!(s, "define ptr @{}_name(i32 %v) {{", e.name);
        let _ = writeln!(s, "entry:");
        let _ = writeln!(s, "  switch i32 %v, label %def [");
        for (i, v) in e.variants.iter().enumerate() {
            let _ = writeln!(s, "    i32 {i}, label %v_{i}");
            let _ = v;
        }
        let _ = writeln!(s, "  ]");
        for (i, v) in e.variants.iter().enumerate() {
            let gp = self.emit_str_ptr(v);
            let _ = writeln!(s, "v_{i}:");
            let _ = writeln!(s, "  ret ptr {gp}");
        }
        let q = self.emit_str_ptr("?");
        let _ = writeln!(s, "def:");
        let _ = writeln!(s, "  ret ptr {q}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    /// Returns true if `ty` may hold a value that must always be tracked by the
    /// cycle collector (trait object, closure, channel/task); otherwise collects
    /// direct class targets into `edges`.
    pub(super) fn ty_gc_edges(&self, ty: &LTy, edges: &mut HashSet<String>) -> bool {
        match ty {
            LTy::Int
            | LTy::Float
            | LTy::Bool
            | LTy::Str
            | LTy::Path
            | LTy::File
            | LTy::Error
            | LTy::Bytes
            | LTy::Enum(_)
            | LTy::UnitRes
            | LTy::Void => false,
            LTy::Class(name) => {
                edges.insert(name.clone());
                false
            }
            LTy::Trait(_) | LTy::Fn { .. } | LTy::Chan(_) | LTy::Task => true,
            LTy::Array(inner) | LTy::Set(inner) | LTy::Opt(inner) | LTy::Res(inner) => {
                self.ty_gc_edges(inner, edges)
            }
            LTy::Map(k, v) => {
                let a = self.ty_gc_edges(k, edges);
                let b = self.ty_gc_edges(v, edges);
                a || b
            }
        }
    }

    /// A class must participate in cycle collection if it can hold an always
    /// tracked value, if it is part of a cycle in the type graph that contains
    /// at least one mutable reference edge (`var` field or mutable container),
    /// or if it can reach such a class. Purely immutable DAGs (all cycle edges
    /// are `let` class/optional fields) cannot form cycles at runtime and are
    /// freed eagerly by reference counting.
    pub(super) fn compute_class_needs_gc(&mut self, class_list: &[ClassDecl]) {
        let names: Vec<String> = class_list.iter().map(|c| c.name.clone()).collect();
        let mut edges: HashMap<String, HashSet<String>> = HashMap::new();
        let mut mut_edges: HashMap<String, HashSet<String>> = HashMap::new();
        let mut sink: HashMap<String, bool> = HashMap::new();
        for c in class_list {
            let mut targets = HashSet::new();
            let mut mut_targets = HashSet::new();
            let mut always = false;
            for f in c.header_fields.iter().chain(c.body_fields.iter()) {
                let ty = self.lty(&f.ty);
                let mut f_targets = HashSet::new();
                if self.ty_gc_edges(&ty, &mut f_targets) {
                    always = true;
                }
                let container_mut = Self::ty_has_mutable_container(&ty);
                for t in f_targets {
                    if f.is_var || container_mut {
                        mut_targets.insert(t.clone());
                    }
                    targets.insert(t);
                }
            }
            for t in &targets {
                if !self.class_names.contains(t) {
                    always = true;
                }
            }
            edges.insert(c.name.clone(), targets);
            mut_edges.insert(c.name.clone(), mut_targets);
            sink.insert(c.name.clone(), always);
        }
        let mut reach: HashMap<String, HashSet<String>> = HashMap::new();
        for n in &names {
            let mut r = HashSet::new();
            let mut stack: Vec<String> = edges
                .get(n)
                .map(|e| e.iter().cloned().collect())
                .unwrap_or_default();
            while let Some(x) = stack.pop() {
                if r.insert(x.clone()) {
                    if let Some(next) = edges.get(&x) {
                        for y in next {
                            if !r.contains(y) {
                                stack.push(y.clone());
                            }
                        }
                    }
                }
            }
            reach.insert(n.clone(), r);
        }
        // A runtime cycle must include at least one mutable edge (u, v) where
        // u is reachable from v (or u == v).
        let mut tracked: HashMap<String, bool> = HashMap::new();
        for n in &names {
            let on_mut_cycle = mut_edges.get(n).is_some_and(|me| {
                me.iter()
                    .any(|v| v == n || reach.get(v).is_some_and(|rv| rv.contains(n)))
            });
            tracked.insert(n.clone(), sink.get(n).copied().unwrap_or(true) || on_mut_cycle);
        }
        loop {
            let mut changed = false;
            for n in &names {
                if !tracked[n] {
                    let hits = reach
                        .get(n)
                        .is_some_and(|r| r.iter().any(|t| tracked.get(t).copied().unwrap_or(true)));
                    if hits {
                        tracked.insert(n.clone(), true);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        self.class_needs_gc = tracked;
    }

    pub(super) fn ty_has_mutable_container(ty: &LTy) -> bool {
        match ty {
            LTy::Array(_) | LTy::Bytes | LTy::Map(_, _) | LTy::Set(_) => true,
            LTy::Opt(inner) | LTy::Res(inner) => Self::ty_has_mutable_container(inner),
            _ => false,
        }
    }

    pub(super) fn emit_class_hooks(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let size = self.class_sizes[cn];
        let is_send = if self.has_concurrency && self.sendable_classes.contains(cn) {
            "true"
        } else {
            "false"
        };
        let name_ptr = self.emit_str_ptr(cn);
        let needs_gc = if self.class_needs_gc.get(cn).copied().unwrap_or(true) {
            "true"
        } else {
            "false"
        };

        // visit
        let mut v = String::new();
        let _ = writeln!(v, "define void @{cn}_visit(ptr %obj, ptr %cb, ptr %ctx) {{");
        let _ = writeln!(v, "entry:");
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            if matches!(ty, LTy::Class(_) | LTy::Fn { .. }) {
                let fp = self.reg();
                let ch = self.reg();
                let nn = self.reg();
                let tl = self.lbl("vis_y");
                let nl = self.lbl("vis_n");
                let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                let _ = writeln!(v, "  {ch} = load ptr, ptr {fp}");
                let _ = writeln!(v, "  {nn} = icmp ne ptr {ch}, null");
                let _ = writeln!(v, "  br i1 {nn}, label %{tl}, label %{nl}");
                let _ = writeln!(v, "{tl}:");
                let _ = writeln!(v, "  call void %cb(ptr {ch}, ptr %ctx)");
                let _ = writeln!(v, "  br label %{nl}");
                let _ = writeln!(v, "{nl}:");
            } else if matches!(ty, LTy::Trait(_)) {
                let fp = self.reg();
                let op = self.reg();
                let ch = self.reg();
                let nn = self.reg();
                let tl = self.lbl("vist_y");
                let nl = self.lbl("vist_n");
                let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                let _ = writeln!(v, "  {op} = getelementptr inbounds %CuneTrait, ptr {fp}, i32 0, i32 0");
                let _ = writeln!(v, "  {ch} = load ptr, ptr {op}");
                let _ = writeln!(v, "  {nn} = icmp ne ptr {ch}, null");
                let _ = writeln!(v, "  br i1 {nn}, label %{tl}, label %{nl}");
                let _ = writeln!(v, "{tl}:");
                let _ = writeln!(v, "  call void %cb(ptr {ch}, ptr %ctx)");
                let _ = writeln!(v, "  br label %{nl}");
                let _ = writeln!(v, "{nl}:");
            } else if let LTy::Array(inner) = &ty {
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(v, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(v, "  call void @cune_arr_visit(ptr {ch}, ptr %cb, ptr %ctx)");
                }
            } else if let LTy::Set(inner) = &ty {
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(v, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(v, "  call void @cune_oset_visit(ptr {ch}, ptr %cb, ptr %ctx)");
                }
            } else if let LTy::Map(k, val_t) = &ty {
                if matches!(val_t.as_ref(), LTy::Class(_) | LTy::Fn { .. }) {
                    let fp = self.reg();
                    let ch = self.reg();
                    let vf = if **k == LTy::Int { "cune_imap_visit" } else { "cune_map_visit" };
                    let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(v, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(v, "  call void @{vf}(ptr {ch}, ptr %cb, ptr %ctx)");
                }
            } else if let LTy::Opt(inner) = &ty {
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_)) {
                    let opt_ir = ty.ir_ty();
                    let fp = self.reg();
                    let optv = self.reg();
                    let has = self.reg();
                    let ch = self.reg();
                    let nn = self.reg();
                    let ok = self.reg();
                    let tl = self.lbl("viso_y");
                    let nl = self.lbl("viso_n");
                    let _ = writeln!(v, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(v, "  {optv} = load {opt_ir}, ptr {fp}");
                    let _ = writeln!(v, "  {has} = extractvalue {opt_ir} {optv}, 0");
                    if matches!(inner.as_ref(), LTy::Trait(_)) {
                        let tr = self.reg();
                        let _ = writeln!(v, "  {tr} = extractvalue %CuneOpt_trait {optv}, 1");
                        let _ = writeln!(v, "  {ch} = extractvalue %CuneTrait {tr}, 0");
                    } else {
                        let _ = writeln!(v, "  {ch} = extractvalue {opt_ir} {optv}, 1");
                    }
                    let _ = writeln!(v, "  {nn} = icmp ne ptr {ch}, null");
                    let _ = writeln!(v, "  {ok} = and i1 {has}, {nn}");
                    let _ = writeln!(v, "  br i1 {ok}, label %{tl}, label %{nl}");
                    let _ = writeln!(v, "{tl}:");
                    let _ = writeln!(v, "  call void %cb(ptr {ch}, ptr %ctx)");
                    let _ = writeln!(v, "  br label %{nl}");
                    let _ = writeln!(v, "{nl}:");
                }
            }
        }
        let _ = writeln!(v, "  ret void");
        let _ = writeln!(v, "}}\n");
        self.defs.push_str(&v);

        // drop
        let mut d = String::new();
        let _ = writeln!(d, "define void @{cn}_drop(ptr %obj) {{");
        let _ = writeln!(d, "entry:");
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            match ty {
                LTy::Class(_) | LTy::Fn { .. } => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(d, "  call void @cune_unlink_release(ptr {ch})");
                }
                LTy::Trait(_) => {
                    let fp = self.reg();
                    let op = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {op} = getelementptr inbounds %CuneTrait, ptr {fp}, i32 0, i32 0");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {op}");
                    let _ = writeln!(d, "  call void @cune_unlink_release(ptr {ch})");
                }
                LTy::Opt(ref inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. } | LTy::Trait(_)) => {
                    let opt_ir = ty.ir_ty();
                    let fp = self.reg();
                    let optv = self.reg();
                    let has = self.reg();
                    let ch = self.reg();
                    let tl = self.lbl("drpo_y");
                    let nl = self.lbl("drpo_n");
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {optv} = load {opt_ir}, ptr {fp}");
                    let _ = writeln!(d, "  {has} = extractvalue {opt_ir} {optv}, 0");
                    if matches!(inner.as_ref(), LTy::Trait(_)) {
                        let tr = self.reg();
                        let _ = writeln!(d, "  {tr} = extractvalue %CuneOpt_trait {optv}, 1");
                        let _ = writeln!(d, "  {ch} = extractvalue %CuneTrait {tr}, 0");
                    } else {
                        let _ = writeln!(d, "  {ch} = extractvalue {opt_ir} {optv}, 1");
                    }
                    let _ = writeln!(d, "  br i1 {has}, label %{tl}, label %{nl}");
                    let _ = writeln!(d, "{tl}:");
                    let _ = writeln!(d, "  call void @cune_unlink_release(ptr {ch})");
                    let _ = writeln!(d, "  br label %{nl}");
                    let _ = writeln!(d, "{nl}:");
                }
                LTy::Array(_) | LTy::Bytes => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    if let Some(df) = Self::col_heap_detach_fn(&ty) {
                        let _ = writeln!(d, "  call void @{df}(ptr {ch})");
                    }
                    let _ = writeln!(d, "  call void @cune_arr_free(ptr {ch})");
                }
                LTy::Set(ref e) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let fn_n = Self::set_kind(e.as_ref()).0.to_string() + "_free";
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    if let Some(df) = Self::col_heap_detach_fn(&ty) {
                        let _ = writeln!(d, "  call void @{df}(ptr {ch})");
                    }
                    let _ = writeln!(d, "  call void @{fn_n}(ptr {ch})");
                }
                LTy::Map(ref k, _) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let fn_n = if **k == LTy::Int { "cune_imap_free" } else { "cune_map_free" };
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    if let Some(df) = Self::col_heap_detach_fn(&ty) {
                        let _ = writeln!(d, "  call void @{df}(ptr {ch})");
                    }
                    let _ = writeln!(d, "  call void @{fn_n}(ptr {ch})");
                }
                LTy::Chan(_) => {
                    let fp = self.reg();
                    let ch = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ch} = load ptr, ptr {fp}");
                    let _ = writeln!(d, "  call void @cune_chan_release(ptr {ch})");
                }
                LTy::Str | LTy::Path if is_send == "true" => {
                    let fp = self.reg();
                    let sv = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {sv} = load ptr, ptr {fp}");
                    let _ = writeln!(d, "  call void @cune_str_free_owned(ptr {sv})");
                }
                LTy::Error if is_send == "true" => {
                    let fp = self.reg();
                    let ev = self.reg();
                    let msg = self.reg();
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {ev} = load %CuneError, ptr {fp}");
                    let _ = writeln!(d, "  {msg} = extractvalue %CuneError {ev}, 0");
                    let _ = writeln!(d, "  call void @cune_str_free_owned(ptr {msg})");
                }
                LTy::Opt(ref inner) if is_send == "true" && matches!(inner.as_ref(), LTy::Str | LTy::Path) => {
                    let fp = self.reg();
                    let optv = self.reg();
                    let has = self.reg();
                    let sv = self.reg();
                    let tl = self.lbl("drps_y");
                    let nl = self.lbl("drps_n");
                    let _ = writeln!(d, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
                    let _ = writeln!(d, "  {optv} = load %CuneOpt_ptr, ptr {fp}");
                    let _ = writeln!(d, "  {has} = extractvalue %CuneOpt_ptr {optv}, 0");
                    let _ = writeln!(d, "  {sv} = extractvalue %CuneOpt_ptr {optv}, 1");
                    let _ = writeln!(d, "  br i1 {has}, label %{tl}, label %{nl}");
                    let _ = writeln!(d, "{tl}:");
                    let _ = writeln!(d, "  call void @cune_str_free_owned(ptr {sv})");
                    let _ = writeln!(d, "  br label %{nl}");
                    let _ = writeln!(d, "{nl}:");
                }
                _ => {}
            }
        }
        let _ = writeln!(d, "  ret void");
        let _ = writeln!(d, "}}\n");
        self.defs.push_str(&d);

        let _ = writeln!(
            self.globals,
            "@{cn}_DESC = constant %CuneTypeDesc {{ ptr {name_ptr}, ptr @{cn}_visit, ptr @{cn}_drop, i1 {is_send}, i1 {needs_gc}, i64 {size} }}"
        );
    }

    pub(super) fn emit_class_debug(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let open_s = self.emit_str_ptr(&format!("{cn}("));
        let comma_s = self.emit_str_ptr(", ");
        let close_s = self.emit_str_ptr(")");
        let null_s = self.emit_str_ptr("null");

        let mut s = String::new();
        let _ = writeln!(s, "define ptr @{cn}_debug(ptr %obj) {{");
        let _ = writeln!(s, "entry:");
        let is_n = self.reg();
        let _ = writeln!(s, "  {is_n} = icmp eq ptr %obj, null");
        let _ = writeln!(s, "  br i1 {is_n}, label %ret_null, label %ok");
        let _ = writeln!(s, "ret_null:");
        let _ = writeln!(s, "  ret ptr {null_s}");
        let _ = writeln!(s, "ok:");
        let acc = self.reg();
        let _ = writeln!(s, "  {acc} = alloca ptr");
        let init = self.reg();
        let _ = writeln!(s, "  {init} = call ptr @cune_fmt_str(ptr {open_s})");
        let _ = writeln!(s, "  store ptr {init}, ptr {acc}");

        let mut first = true;
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            if !f.is_pub {
                continue;
            }
            if !first {
                let a0 = self.reg();
                let a1 = self.reg();
                let _ = writeln!(s, "  {a0} = load ptr, ptr {acc}");
                let _ = writeln!(s, "  {a1} = call ptr @cune_str_cat(ptr {a0}, ptr {comma_s})");
                let _ = writeln!(s, "  store ptr {a1}, ptr {acc}");
            }
            first = false;
            let kstr = self.emit_str_ptr(&format!("{}=", f.name));
            let a0 = self.reg();
            let a1 = self.reg();
            let _ = writeln!(s, "  {a0} = load ptr, ptr {acc}");
            let _ = writeln!(s, "  {a1} = call ptr @cune_str_cat(ptr {a0}, ptr {kstr})");
            let _ = writeln!(s, "  store ptr {a1}, ptr {acc}");

            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            let fp = self.reg();
            let fv = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr %obj, i32 0, i32 {idx}");
            let _ = writeln!(s, "  {fv} = load {}, ptr {fp}", ty.ir_ty());
            let fmted = self.fmt_value_into(&mut s, &fv, &ty, true);
            let a2 = self.reg();
            let a3 = self.reg();
            let _ = writeln!(s, "  {a2} = load ptr, ptr {acc}");
            let _ = writeln!(s, "  {a3} = call ptr @cune_str_cat(ptr {a2}, ptr {fmted})");
            let _ = writeln!(s, "  store ptr {a3}, ptr {acc}");
        }
        let af0 = self.reg();
        let af1 = self.reg();
        let _ = writeln!(s, "  {af0} = load ptr, ptr {acc}");
        let _ = writeln!(s, "  {af1} = call ptr @cune_str_cat(ptr {af0}, ptr {close_s})");
        let _ = writeln!(s, "  ret ptr {af1}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    pub(super) fn fmt_value_into(&mut self, buf: &mut String, val: &str, ty: &LTy, debug: bool) -> String {
        let r = self.reg();
        match ty {
            LTy::Int => {
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_int(i64 {val})");
            }
            LTy::Float => {
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_float(double {val})");
            }
            LTy::Bool => {
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_bool(i1 zeroext {val})");
            }
            LTy::Str | LTy::Path => {
                if debug && *ty == LTy::Str {
                    let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str_debug(ptr {val})");
                } else {
                    let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {val})");
                }
            }
            LTy::Enum(en) => {
                let _ = writeln!(buf, "  {r} = call ptr @{en}_name(i32 {val})");
            }
            LTy::Class(cn) => {
                let _ = writeln!(buf, "  {r} = call ptr @{cn}_debug(ptr {val})");
            }
            LTy::Fn { .. } => {
                let s = self.emit_str_ptr("<fun>");
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {s})");
            }
            LTy::Array(elem_ty) => {
                return self.fmt_seq_into(buf, val, elem_ty, "[", ", ", "]", debug);
            }
            LTy::Bytes => {
                return self.fmt_seq_into(buf, val, &LTy::Bytes, "[", ", ", "]", debug);
            }
            LTy::Set(inner) => {
                let kind = Self::set_kind(inner).0;
                let values = self.reg();
                let _ = writeln!(buf, "  {values} = call ptr @{kind}_values(ptr {val})");
                let formatted = self.fmt_seq_into(buf, &values, inner, "{", ", ", "}", debug);
                let _ = writeln!(buf, "  call void @cune_arr_free(ptr {values})");
                return formatted;
            }
            LTy::Map(k, v) => {
                let key_ty = (**k).clone();
                let val_ty = (**v).clone();
                let base = if key_ty == LTy::Int { "cune_imap" } else { "cune_map" };
                let keys = self.reg();
                let values = self.reg();
                let sb = self.reg();
                let open = self.emit_str_ptr("{");
                let close = self.emit_str_ptr("}");
                let colon = self.emit_str_ptr(": ");
                let comma = self.emit_str_ptr(", ");
                let _ = writeln!(buf, "  {keys} = call ptr @{base}_keys(ptr {val})");
                let _ = writeln!(buf, "  {values} = call ptr @{base}_values(ptr {val})");
                let _ = writeln!(buf, "  {sb} = call ptr @cune_sb_new()");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr {sb}, ptr {open})");
                let len = self.reg();
                let ip = self.reg();
                let lp = self.lbl("mfmt_lp");
                let bd = self.lbl("mfmt_bd");
                let sep_y = self.lbl("mfmt_sep");
                let sep_n = self.lbl("mfmt_nosep");
                let end_l = self.lbl("mfmt_end");
                let _ = writeln!(buf, "  {len} = call i64 @cune_arr_len(ptr {keys})");
                let _ = writeln!(buf, "  {ip} = alloca i64");
                let _ = writeln!(buf, "  store i64 0, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{lp}:");
                let iv = self.reg();
                let cmp = self.reg();
                let _ = writeln!(buf, "  {iv} = load i64, ptr {ip}");
                let _ = writeln!(buf, "  {cmp} = icmp slt i64 {iv}, {len}");
                let _ = writeln!(buf, "  br i1 {cmp}, label %{bd}, label %{end_l}");
                let _ = writeln!(buf, "{bd}:");
                let gt0 = self.reg();
                let _ = writeln!(buf, "  {gt0} = icmp sgt i64 {iv}, 0");
                let _ = writeln!(buf, "  br i1 {gt0}, label %{sep_y}, label %{sep_n}");
                let _ = writeln!(buf, "{sep_y}:");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr {sb}, ptr {comma})");
                let _ = writeln!(buf, "  br label %{sep_n}");
                let _ = writeln!(buf, "{sep_n}:");
                let kdata = self.reg();
                let kep = self.reg();
                let kval = self.reg();
                let _ = writeln!(buf, "  {kdata} = call ptr @cune_arr_data(ptr {keys})");
                let _ = writeln!(buf, "  {kep} = getelementptr inbounds {}, ptr {kdata}, i64 {iv}", key_ty.ir_ty());
                let _ = writeln!(buf, "  {kval} = load {}, ptr {kep}", key_ty.ir_ty());
                let kfmt = self.fmt_value_into(buf, &kval, &key_ty, debug);
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr {sb}, ptr {kfmt})");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr {sb}, ptr {colon})");
                let vdata = self.reg();
                let vep = self.reg();
                let vval = self.reg();
                let _ = writeln!(buf, "  {vdata} = call ptr @cune_arr_data(ptr {values})");
                let _ = writeln!(buf, "  {vep} = getelementptr inbounds {}, ptr {vdata}, i64 {iv}", val_ty.ir_ty());
                let _ = writeln!(buf, "  {vval} = load {}, ptr {vep}", val_ty.ir_ty());
                let vfmt = self.fmt_value_into(buf, &vval, &val_ty, debug);
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr {sb}, ptr {vfmt})");
                let nxt = self.reg();
                let _ = writeln!(buf, "  {nxt} = add i64 {iv}, 1");
                let _ = writeln!(buf, "  store i64 {nxt}, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{end_l}:");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr {sb}, ptr {close})");
                let result = self.reg();
                let _ = writeln!(buf, "  {result} = call ptr @cune_sb_take(ptr {sb})");
                let _ = writeln!(buf, "  call void @cune_arr_free(ptr {keys})");
                let _ = writeln!(buf, "  call void @cune_arr_free(ptr {values})");
                return result;
            }
            LTy::Error => {
                let msg = self.reg();
                let _ = writeln!(buf, "  {msg} = extractvalue %CuneError {val}, 0");
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {msg})");
            }
            LTy::Opt(inner) => {
                let ir = ty.ir_ty();
                let has = self.reg();
                let payload = self.reg();
                let slot = self.reg();
                let some_l = self.lbl("fmt_opt_some");
                let none_l = self.lbl("fmt_opt_none");
                let end_l = self.lbl("fmt_opt_end");
                let _ = writeln!(buf, "  {has} = extractvalue {ir} {val}, 0");
                let _ = writeln!(buf, "  {payload} = extractvalue {ir} {val}, 1");
                let _ = writeln!(buf, "  {slot} = alloca ptr");
                let _ = writeln!(buf, "  br i1 {has}, label %{some_l}, label %{none_l}");
                let _ = writeln!(buf, "{some_l}:");
                let formatted = self.fmt_value_into(buf, &payload, inner, debug);
                let _ = writeln!(buf, "  store ptr {formatted}, ptr {slot}");
                let _ = writeln!(buf, "  br label %{end_l}");
                let _ = writeln!(buf, "{none_l}:");
                let null_s = self.emit_str_ptr("null");
                let null_f = self.reg();
                let _ = writeln!(buf, "  {null_f} = call ptr @cune_fmt_str(ptr {null_s})");
                let _ = writeln!(buf, "  store ptr {null_f}, ptr {slot}");
                let _ = writeln!(buf, "  br label %{end_l}");
                let _ = writeln!(buf, "{end_l}:");
                let _ = writeln!(buf, "  {r} = load ptr, ptr {slot}");
            }
            LTy::Res(inner) => {
                let ir = ty.ir_ty();
                let ok = self.reg();
                let payload = self.reg();
                let err = self.reg();
                let msg = self.reg();
                let slot = self.reg();
                let prefix_ok = self.emit_str_ptr("ok: ");
                let prefix_err = self.emit_str_ptr("error: ");
                let ok_l = self.lbl("fmt_res_ok");
                let err_l = self.lbl("fmt_res_err");
                let end_l = self.lbl("fmt_res_end");
                let _ = writeln!(buf, "  {ok} = extractvalue {ir} {val}, 0");
                let _ = writeln!(buf, "  {payload} = extractvalue {ir} {val}, 1");
                let _ = writeln!(buf, "  {err} = extractvalue {ir} {val}, 2");
                let _ = writeln!(buf, "  {msg} = extractvalue %CuneError {err}, 0");
                let _ = writeln!(buf, "  {slot} = alloca ptr");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{err_l}");
                let _ = writeln!(buf, "{ok_l}:");
                let formatted = self.fmt_value_into(buf, &payload, inner, debug);
                let ok_full = self.reg();
                let _ = writeln!(buf, "  {ok_full} = call ptr @cune_str_cat(ptr {prefix_ok}, ptr {formatted})");
                let _ = writeln!(buf, "  store ptr {ok_full}, ptr {slot}");
                let _ = writeln!(buf, "  br label %{end_l}");
                let _ = writeln!(buf, "{err_l}:");
                let err_full = self.reg();
                let _ = writeln!(buf, "  {err_full} = call ptr @cune_str_cat(ptr {prefix_err}, ptr {msg})");
                let _ = writeln!(buf, "  store ptr {err_full}, ptr {slot}");
                let _ = writeln!(buf, "  br label %{end_l}");
                let _ = writeln!(buf, "{end_l}:");
                let _ = writeln!(buf, "  {r} = load ptr, ptr {slot}");
            }
            LTy::UnitRes => {
                let ok = self.reg();
                let err = self.reg();
                let msg = self.reg();
                let slot = self.reg();
                let ok_l = self.lbl("fmt_ures_ok");
                let err_l = self.lbl("fmt_ures_err");
                let end_l = self.lbl("fmt_ures_end");
                let _ = writeln!(buf, "  {ok} = extractvalue %CuneUnitRes {val}, 0");
                let _ = writeln!(buf, "  {err} = extractvalue %CuneUnitRes {val}, 1");
                let _ = writeln!(buf, "  {slot} = alloca ptr");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{err_l}");
                let _ = writeln!(buf, "{ok_l}:");
                let ok_s = self.emit_str_ptr("ok");
                let ok_f = self.reg();
                let _ = writeln!(buf, "  {ok_f} = call ptr @cune_fmt_str(ptr {ok_s})");
                let _ = writeln!(buf, "  store ptr {ok_f}, ptr {slot}");
                let _ = writeln!(buf, "  br label %{end_l}");
                let _ = writeln!(buf, "{err_l}:");
                let prefix = self.emit_str_ptr("error: ");
                let full = self.reg();
                let _ = writeln!(buf, "  {msg} = call ptr @cune_fmt_str(ptr {err})");
                let _ = writeln!(buf, "  {full} = call ptr @cune_str_cat(ptr {prefix}, ptr {msg})");
                let _ = writeln!(buf, "  store ptr {full}, ptr {slot}");
                let _ = writeln!(buf, "  br label %{end_l}");
                let _ = writeln!(buf, "{end_l}:");
                let _ = writeln!(buf, "  {r} = load ptr, ptr {slot}");
            }
            _ => {
                let e = self.emit_str_ptr("");
                let _ = writeln!(buf, "  {r} = call ptr @cune_fmt_str(ptr {e})");
            }
        }
        r
    }

    fn fmt_seq_into(
        &mut self,
        buf: &mut String,
        val: &str,
        elem_ty: &LTy,
        open: &str,
        sep: &str,
        close: &str,
        debug: bool,
    ) -> String {
        let open_b = self.emit_str_ptr(open);
        let sep_b = self.emit_str_ptr(sep);
        let close_b = self.emit_str_ptr(close);
        let acc = self.reg();
        let init = self.reg();
        let len = self.reg();
        let ip = self.reg();
        let lp = self.lbl("afmt_lp");
        let bd = self.lbl("afmt_bd");
        let sep_y = self.lbl("afmt_sep");
        let sep_n = self.lbl("afmt_nosep");
        let end_l = self.lbl("afmt_end");
        let _ = writeln!(buf, "  {acc} = alloca ptr");
        let _ = writeln!(buf, "  {init} = call ptr @cune_fmt_str(ptr {open_b})");
        let _ = writeln!(buf, "  store ptr {init}, ptr {acc}");
        let _ = writeln!(buf, "  {len} = call i64 @cune_arr_len(ptr {val})");
        let _ = writeln!(buf, "  {ip} = alloca i64");
        let _ = writeln!(buf, "  store i64 0, ptr {ip}");
        let _ = writeln!(buf, "  br label %{lp}");
        let _ = writeln!(buf, "{lp}:");
        let iv = self.reg();
        let cmp = self.reg();
        let _ = writeln!(buf, "  {iv} = load i64, ptr {ip}");
        let _ = writeln!(buf, "  {cmp} = icmp slt i64 {iv}, {len}");
        let _ = writeln!(buf, "  br i1 {cmp}, label %{bd}, label %{end_l}");
        let _ = writeln!(buf, "{bd}:");
        let gt0 = self.reg();
        let _ = writeln!(buf, "  {gt0} = icmp sgt i64 {iv}, 0");
        let _ = writeln!(buf, "  br i1 {gt0}, label %{sep_y}, label %{sep_n}");
        let _ = writeln!(buf, "{sep_y}:");
        let a0 = self.reg();
        let a1 = self.reg();
        let _ = writeln!(buf, "  {a0} = load ptr, ptr {acc}");
        let _ = writeln!(buf, "  {a1} = call ptr @cune_str_cat(ptr {a0}, ptr {sep_b})");
        let _ = writeln!(buf, "  store ptr {a1}, ptr {acc}");
        let _ = writeln!(buf, "  br label %{sep_n}");
        let _ = writeln!(buf, "{sep_n}:");
        let data = self.reg();
        let ep = self.reg();
        let _ = writeln!(buf, "  {data} = call ptr @cune_arr_data(ptr {val})");
        let ef = if *elem_ty == LTy::Bytes {
            let bv = self.reg();
            let ev = self.reg();
            let _ = writeln!(buf, "  {ep} = getelementptr inbounds i8, ptr {data}, i64 {iv}");
            let _ = writeln!(buf, "  {bv} = load i8, ptr {ep}");
            let _ = writeln!(buf, "  {ev} = zext i8 {bv} to i64");
            self.fmt_value_into(buf, &ev, &LTy::Int, debug)
        } else {
            let ev = self.reg();
            let _ = writeln!(buf, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {iv}", elem_ty.ir_ty());
            let _ = writeln!(buf, "  {ev} = load {}, ptr {ep}", elem_ty.ir_ty());
            self.fmt_value_into(buf, &ev, elem_ty, debug)
        };
        let a2 = self.reg();
        let a3 = self.reg();
        let _ = writeln!(buf, "  {a2} = load ptr, ptr {acc}");
        let _ = writeln!(buf, "  {a3} = call ptr @cune_str_cat(ptr {a2}, ptr {ef})");
        let _ = writeln!(buf, "  store ptr {a3}, ptr {acc}");
        let nxt = self.reg();
        let _ = writeln!(buf, "  {nxt} = add i64 {iv}, 1");
        let _ = writeln!(buf, "  store i64 {nxt}, ptr {ip}");
        let _ = writeln!(buf, "  br label %{lp}");
        let _ = writeln!(buf, "{end_l}:");
        let af = self.reg();
        let out = self.reg();
        let _ = writeln!(buf, "  {af} = load ptr, ptr {acc}");
        let _ = writeln!(buf, "  {out} = call ptr @cune_str_cat(ptr {af}, ptr {close_b})");
        out
    }

    pub(super) fn fmt_link_opt_class_field(&mut self, fp: &str, opt_val: &str) -> String {
        let mut out = String::new();
        let has = self.reg();
        let raw = self.reg();
        let np = self.reg();
        let has_p = self.reg();
        let ptr_p = self.reg();
        let _ = writeln!(out, "  {has} = extractvalue %CuneOpt_ptr {opt_val}, 0");
        let _ = writeln!(out, "  {raw} = extractvalue %CuneOpt_ptr {opt_val}, 1");
        let _ = writeln!(out, "  {np} = select i1 {has}, ptr {raw}, ptr null");
        let _ = writeln!(out, "  {has_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 0");
        let _ = writeln!(out, "  {ptr_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 1");
        let _ = writeln!(out, "  store i1 {has}, ptr {has_p}");
        let _ = writeln!(out, "  call void @cune_link_field(ptr {ptr_p}, ptr {np})");
        out
    }

    /// Store vtable and link the object pointer of a `Trait` field.
    pub(super) fn fmt_link_trait_field(&mut self, fp: &str, val: &str) -> String {
        let mut out = String::new();
        let obj = self.reg();
        let vt = self.reg();
        let f0 = self.reg();
        let f1 = self.reg();
        let _ = writeln!(out, "  {obj} = extractvalue %CuneTrait {val}, 0");
        let _ = writeln!(out, "  {vt} = extractvalue %CuneTrait {val}, 1");
        let _ = writeln!(out, "  {f0} = getelementptr inbounds %CuneTrait, ptr {fp}, i32 0, i32 0");
        let _ = writeln!(out, "  {f1} = getelementptr inbounds %CuneTrait, ptr {fp}, i32 0, i32 1");
        let _ = writeln!(out, "  store ptr {vt}, ptr {f1}");
        let _ = writeln!(out, "  call void @cune_link_field(ptr {f0}, ptr {obj})");
        out
    }

    /// Store `Optional<Trait>` field: presence flag, vtable, and linked object pointer.
    pub(super) fn fmt_link_opt_trait_field(&mut self, fp: &str, opt_val: &str) -> String {
        let mut out = String::new();
        let has = self.reg();
        let tr = self.reg();
        let obj = self.reg();
        let vt = self.reg();
        let np = self.reg();
        let has_p = self.reg();
        let tr_p = self.reg();
        let f0 = self.reg();
        let f1 = self.reg();
        let _ = writeln!(out, "  {has} = extractvalue %CuneOpt_trait {opt_val}, 0");
        let _ = writeln!(out, "  {tr} = extractvalue %CuneOpt_trait {opt_val}, 1");
        let _ = writeln!(out, "  {obj} = extractvalue %CuneTrait {tr}, 0");
        let _ = writeln!(out, "  {vt} = extractvalue %CuneTrait {tr}, 1");
        let _ = writeln!(out, "  {np} = select i1 {has}, ptr {obj}, ptr null");
        let _ = writeln!(out, "  {has_p} = getelementptr inbounds %CuneOpt_trait, ptr {fp}, i32 0, i32 0");
        let _ = writeln!(out, "  {tr_p} = getelementptr inbounds %CuneOpt_trait, ptr {fp}, i32 0, i32 1");
        let _ = writeln!(out, "  {f0} = getelementptr inbounds %CuneTrait, ptr {tr_p}, i32 0, i32 0");
        let _ = writeln!(out, "  {f1} = getelementptr inbounds %CuneTrait, ptr {tr_p}, i32 0, i32 1");
        let _ = writeln!(out, "  store i1 {has}, ptr {has_p}");
        let _ = writeln!(out, "  store ptr {vt}, ptr {f1}");
        let _ = writeln!(out, "  call void @cune_link_field(ptr {f0}, ptr {np})");
        out
    }

    pub(super) fn emit_class_ctor(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let size = self.class_sizes[cn];
        let mut params = Vec::new();
        for f in &c.header_fields {
            let ty = self.lty(&f.ty);
            params.push(format!("{} %p_{}", ty.ir_ty(), f.name));
        }
        let mut s = String::new();
        let ih = if c.header_fields.len() + c.body_fields.len() <= 12 {
            " inlinehint"
        } else {
            ""
        };
        let _ = writeln!(s, "define ptr @{cn}_new({}){ih} {{", params.join(", "));
        let _ = writeln!(s, "entry:");
        let is_send = self.has_concurrency && self.sendable_classes.contains(cn);
        let needs_gc = self.class_needs_gc.get(cn).copied().unwrap_or(true);
        let nogc_fast = !is_send && !needs_gc && c.body_fields.is_empty();
        let obj = self.reg();
        if nogc_fast {
            let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj_nogc_unzeroed(i64 {size}, ptr @{cn}_DESC)");
        } else {
            let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        }
        for f in &c.header_fields {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            if matches!(ty, LTy::Class(_) | LTy::Fn { .. }) {
                if nogc_fast {
                    let _ = writeln!(s, "  call void @cune_retain(ptr %p_{})", f.name);
                    let _ = writeln!(s, "  store ptr %p_{}, ptr {fp}", f.name);
                } else {
                    let _ = writeln!(s, "  call void @cune_link_field(ptr {fp}, ptr %p_{})", f.name);
                }
            } else if matches!(ty, LTy::Trait(_)) {
                let snippet = self.fmt_link_trait_field(&fp, &format!("%p_{}", f.name));
                s.push_str(&snippet);
            } else if matches!(&ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Class(_) | LTy::Fn { .. })) {
                if nogc_fast {
                    let has = self.reg();
                    let raw = self.reg();
                    let np = self.reg();
                    let has_p = self.reg();
                    let ptr_p = self.reg();
                    let _ = writeln!(s, "  {has} = extractvalue %CuneOpt_ptr %p_{}, 0", f.name);
                    let _ = writeln!(s, "  {raw} = extractvalue %CuneOpt_ptr %p_{}, 1", f.name);
                    let _ = writeln!(s, "  {np} = select i1 {has}, ptr {raw}, ptr null");
                    let _ = writeln!(s, "  {has_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 0");
                    let _ = writeln!(s, "  {ptr_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 1");
                    let _ = writeln!(s, "  store i1 {has}, ptr {has_p}");
                    let _ = writeln!(s, "  call void @cune_retain(ptr {np})");
                    let _ = writeln!(s, "  store ptr {np}, ptr {ptr_p}");
                } else {
                    let snippet = self.fmt_link_opt_class_field(&fp, &format!("%p_{}", f.name));
                    s.push_str(&snippet);
                }
            } else if matches!(&ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Trait(_))) {
                let snippet = self.fmt_link_opt_trait_field(&fp, &format!("%p_{}", f.name));
                s.push_str(&snippet);
            } else if matches!(ty, LTy::Chan(_)) {
                let cloned = self.reg();
                let _ = writeln!(s, "  {cloned} = call ptr @cune_chan_clone(ptr %p_{})", f.name);
                let _ = writeln!(s, "  store ptr {cloned}, ptr {fp}");
            } else if is_send && matches!(ty, LTy::Str | LTy::Path) {
                let dup = self.reg();
                let _ = writeln!(s, "  {dup} = call ptr @cune_str_dup_owned(ptr %p_{})", f.name);
                let _ = writeln!(s, "  store ptr {dup}, ptr {fp}");
            } else if is_send && matches!(ty, LTy::Error) {
                let msg = self.reg();
                let dup = self.reg();
                let err = self.reg();
                let _ = writeln!(s, "  {msg} = extractvalue %CuneError %p_{}, 0", f.name);
                let _ = writeln!(s, "  {dup} = call ptr @cune_str_dup_owned(ptr {msg})");
                let _ = writeln!(s, "  {err} = insertvalue %CuneError zeroinitializer, ptr {dup}, 0");
                let _ = writeln!(s, "  store %CuneError {err}, ptr {fp}");
            } else if is_send && matches!(&ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Str | LTy::Path)) {
                let has = self.reg();
                let raw = self.reg();
                let sel = self.reg();
                let dup = self.reg();
                let has_p = self.reg();
                let ptr_p = self.reg();
                let _ = writeln!(s, "  {has} = extractvalue %CuneOpt_ptr %p_{}, 0", f.name);
                let _ = writeln!(s, "  {raw} = extractvalue %CuneOpt_ptr %p_{}, 1", f.name);
                let _ = writeln!(s, "  {sel} = select i1 {has}, ptr {raw}, ptr null");
                let _ = writeln!(s, "  {dup} = call ptr @cune_str_dup_owned(ptr {sel})");
                let _ = writeln!(s, "  {has_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 0");
                let _ = writeln!(s, "  {ptr_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 1");
                let _ = writeln!(s, "  store i1 {has}, ptr {has_p}");
                let _ = writeln!(s, "  store ptr {dup}, ptr {ptr_p}");
            } else {
                if let Some(af) = Self::col_heap_attach_fn(&ty) {
                    let _ = writeln!(s, "  call void @{af}(ptr %p_{})", f.name);
                }
                let _ = writeln!(s, "  store {} %p_{}, ptr {fp}", ty.ir_ty(), f.name);
            }
        }
        for f in &c.body_fields {
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            if let Some(def) = &f.default {
                // `cune_alloc_obj` zeroes the entire object payload, so null
                // defaults for reference/optional fields are already initialized.
                if !nogc_fast
                    && matches!(def, Expr::Null(_))
                    && matches!(ty, LTy::Class(_) | LTy::Trait(_) | LTy::Opt(_))
                {
                    continue;
                }
                let fp = self.reg();
                let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
                if is_send && matches!(ty, LTy::Str | LTy::Path) {
                    let v = self.emit_const_expr(def, &ty);
                    let dup = self.reg();
                    let _ = writeln!(s, "  {dup} = call ptr @cune_str_dup_owned(ptr {v})");
                    let _ = writeln!(s, "  store ptr {dup}, ptr {fp}");
                } else if is_send && matches!(ty, LTy::Error) {
                    self.emit_default_value(&mut s, &fp, &ty, def);
                    let ev = self.reg();
                    let msg = self.reg();
                    let dup = self.reg();
                    let err = self.reg();
                    let _ = writeln!(s, "  {ev} = load %CuneError, ptr {fp}");
                    let _ = writeln!(s, "  {msg} = extractvalue %CuneError {ev}, 0");
                    let _ = writeln!(s, "  {dup} = call ptr @cune_str_dup_owned(ptr {msg})");
                    let _ = writeln!(s, "  {err} = insertvalue %CuneError zeroinitializer, ptr {dup}, 0");
                    let _ = writeln!(s, "  store %CuneError {err}, ptr {fp}");
                } else if is_send && matches!(&ty, LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Str | LTy::Path)) {
                    self.emit_default_value(&mut s, &fp, &ty, def);
                    let optv = self.reg();
                    let has = self.reg();
                    let raw = self.reg();
                    let sel = self.reg();
                    let dup = self.reg();
                    let ptr_p = self.reg();
                    let _ = writeln!(s, "  {optv} = load %CuneOpt_ptr, ptr {fp}");
                    let _ = writeln!(s, "  {has} = extractvalue %CuneOpt_ptr {optv}, 0");
                    let _ = writeln!(s, "  {raw} = extractvalue %CuneOpt_ptr {optv}, 1");
                    let _ = writeln!(s, "  {sel} = select i1 {has}, ptr {raw}, ptr null");
                    let _ = writeln!(s, "  {dup} = call ptr @cune_str_dup_owned(ptr {sel})");
                    let _ = writeln!(s, "  {ptr_p} = getelementptr inbounds %CuneOpt_ptr, ptr {fp}, i32 0, i32 1");
                    let _ = writeln!(s, "  store ptr {dup}, ptr {ptr_p}");
                } else {
                    self.emit_default_value(&mut s, &fp, &ty, def);
                }
            }
        }
        let _ = writeln!(s, "  ret ptr {obj}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    /// Store a field/struct default value. Handles the cases that need real
    /// initialization instructions (empty array/set literals, linked class fields)
    /// instead of a plain `store`, which would emit invalid IR for `[]`/`{}`.
    pub(super) fn map_new_call(k: &LTy, v: &LTy) -> String {
        let is_int = *k == LTy::Int;
        if matches!(v, LTy::Class(_) | LTy::Fn { .. }) {
            if is_int {
                "call ptr @cune_imap_new_obj()".into()
            } else {
                "call ptr @cune_map_new_obj()".into()
            }
        } else if is_int {
            format!("call ptr @cune_imap_new(i64 {})", v.size_bytes())
        } else {
            format!("call ptr @cune_map_new(i64 {})", v.size_bytes())
        }
    }

    pub(super) fn emit_default_value(&mut self, out: &mut String, fp: &str, ty: &LTy, def: &Expr) {
        match (ty, def) {
            (LTy::Array(elem), Expr::Array(elems, _)) if elems.is_empty() => {
                let r = self.reg();
                if matches!(elem.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                    let _ = writeln!(out, "  {r} = call ptr @cune_arr_new_obj()");
                    let _ = writeln!(out, "  call void @cune_arr_heap_attach(ptr {r})");
                } else if matches!(elem.as_ref(), LTy::Array(_)) {
                    let _ = writeln!(out, "  {r} = call ptr @cune_arr_new_arr()");
                } else {
                    let _ = writeln!(out, "  {r} = call ptr @cune_arr_new(i64 {})", elem.size_bytes());
                }
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            (LTy::Set(elem), Expr::Set(elems, _)) if elems.is_empty() => {
                let r = self.reg();
                let _ = writeln!(out, "  {r} = call ptr @{}_new()", Self::set_kind(elem.as_ref()).0);
                if let Some(af) = Self::col_heap_attach_fn(ty) {
                    let _ = writeln!(out, "  call void @{af}(ptr {r})");
                }
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            (LTy::Map(k, v), Expr::Map(entries, _)) if entries.is_empty() => {
                let r = self.reg();
                let mc = Self::map_new_call(k, v);
                let _ = writeln!(out, "  {r} = {mc}");
                if let Some(af) = Self::col_heap_attach_fn(ty) {
                    let _ = writeln!(out, "  call void @{af}(ptr {r})");
                }
                let _ = writeln!(out, "  store ptr {r}, ptr {fp}");
            }
            (LTy::Class(_), _) => {
                let val = self.emit_const_expr(def, ty);
                let _ = writeln!(out, "  call void @cune_link_field(ptr {fp}, ptr {val})");
            }
            (LTy::Trait(_), _) => {
                let val = self.emit_const_expr(def, ty);
                let snippet = self.fmt_link_trait_field(fp, &val);
                out.push_str(&snippet);
            }
            (LTy::Opt(inner), _) if matches!(inner.as_ref(), LTy::Class(_)) => {
                let val = self.emit_const_expr(def, ty);
                let snippet = self.fmt_link_opt_class_field(fp, &val);
                out.push_str(&snippet);
            }
            (LTy::Opt(inner), _) if matches!(inner.as_ref(), LTy::Trait(_)) => {
                let val = self.emit_const_expr(def, ty);
                let snippet = self.fmt_link_opt_trait_field(fp, &val);
                out.push_str(&snippet);
            }
            (LTy::Fn { .. }, Expr::Lambda { params, ret, ret_fallible, body, is_expr, .. }) => {
                let saved_body = std::mem::take(&mut self.body);
                let cv = self.emit_closure_expr(params, ret.as_ref(), *ret_fallible, body, *is_expr);
                let piece = std::mem::replace(&mut self.body, saved_body);
                out.push_str(&piece);
                let _ = writeln!(out, "  call void @cune_link_field(ptr {fp}, ptr {cv})");
                let _ = writeln!(out, "  call void @cune_release(ptr {cv})");
            }
            _ => {
                let v = self.emit_const_expr(def, ty);
                let _ = writeln!(out, "  store {} {v}, ptr {fp}", ty.ir_ty());
            }
        }
    }

    pub(super) fn emit_const_expr(&mut self, expr: &Expr, hint: &LTy) -> String {
        match expr {
            Expr::Int(v, _) => v.to_string(),
            Expr::Float(v, _) => format!("{v:.17e}"),
            Expr::Bool(b, _) => if *b { "true" } else { "false" }.to_string(),
            Expr::Null(_) => match hint {
                LTy::Opt(_) => "zeroinitializer".to_string(),
                _ => "null".to_string(),
            },
            Expr::Str(s, _) => self.emit_str_ptr(s),
            Expr::EnumShorthand(v, _) => {
                if let LTy::Enum(en) = hint {
                    if let Some(pos) = self.enums.get(en).and_then(|vs| vs.iter().position(|x| x == v)) {
                        return pos.to_string();
                    }
                }
                "0".to_string()
            }
            _ => "0".to_string(),
        }
    }

    pub(super) fn ret_lty(&self, ret: &RetType) -> LTy {
        match ret {
            RetType::Unit => LTy::Void,
            RetType::FallibleUnit => LTy::UnitRes,
            RetType::Value(te) => self.lty(te),
            RetType::FallibleValue(te) => LTy::Res(Box::new(self.lty(te))),
        }
    }

    pub(super) fn collect_defers_expr(e: &Expr, out: &mut Vec<Expr>) {
        match e {
            Expr::If { cond, then_body, else_body, .. } => {
                Self::collect_defers_expr(cond, out);
                Self::collect_defers(then_body, out);
                Self::collect_defers(else_body, out);
            }
            Expr::Or { lhs, rhs, .. } => {
                Self::collect_defers_expr(lhs, out);
                match rhs {
                    OrRhs::Block(stmts) | OrRhs::ErrBlock { body: stmts, .. } => {
                        Self::collect_defers(stmts, out);
                    }
                    OrRhs::Value(v) | OrRhs::Retry(v) | OrRhs::Fail(v) => Self::collect_defers_expr(v, out),
                    OrRhs::Return(Some(v)) => Self::collect_defers_expr(v, out),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub(super) fn collect_defers(stmts: &[Stmt], out: &mut Vec<Expr>) {
        for s in stmts {
            match s {
                Stmt::Defer(e, _) => out.push(e.clone()),
                Stmt::Let { init, .. } => Self::collect_defers_expr(init, out),
                Stmt::Assign { target, value, .. } => {
                    Self::collect_defers_expr(target, out);
                    Self::collect_defers_expr(value, out);
                }
                Stmt::Return(Some(e), _) | Stmt::Fail(e, _) | Stmt::Expr(e, _) => {
                    Self::collect_defers_expr(e, out);
                }
                Stmt::If { cond, then_body, else_body, .. } => {
                    Self::collect_defers_expr(cond, out);
                    Self::collect_defers(then_body, out);
                    if let Some(eb) = else_body {
                        Self::collect_defers(eb, out);
                    }
                }
                Stmt::IfLet { expr, then_body, else_body, .. } => {
                    Self::collect_defers_expr(expr, out);
                    Self::collect_defers(then_body, out);
                    if let Some(eb) = else_body {
                        Self::collect_defers(eb, out);
                    }
                }
                Stmt::ForWhile { cond, body, .. } => {
                    Self::collect_defers_expr(cond, out);
                    Self::collect_defers(body, out);
                }
                Stmt::Arena(body, _) => {
                    Self::collect_defers(body, out);
                }
                Stmt::ForIn { iter, body, .. } => {
                    Self::collect_defers_expr(iter, out);
                    Self::collect_defers(body, out);
                }
                _ => {}
            }
        }
    }

}
