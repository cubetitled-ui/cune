use super::*;

impl LlvmCodegen {
    pub(super) fn emit_json_write_helper(&mut self, c: &ClassDecl) {
        let cn = &c.name;
        let null_s = self.emit_str_ptr("null");
        let cyc_err = self.emit_str_ptr("cycle detected in pub field graph");
        let deep_err = self.emit_str_ptr("json nesting too deep");
        let lbrace = self.emit_str_ptr("{");
        let rbrace = self.emit_str_ptr("}");
        let comma = self.emit_str_ptr(",");
        let colon = self.emit_str_ptr(":");

        let mut s = String::new();
        let _ = writeln!(s, "define i1 @{cn}_json_write_inner(ptr %self, ptr %sb, ptr %stack, i32 %depth, ptr %err_out) {{");
        let _ = writeln!(s, "entry:");
        let isn = self.reg();
        let _ = writeln!(s, "  {isn} = icmp eq ptr %self, null");
        let _ = writeln!(s, "  br i1 {isn}, label %is_null, label %chk_cyc");
        let _ = writeln!(s, "is_null:");
        let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {null_s})");
        let _ = writeln!(s, "  ret i1 true");
        let _ = writeln!(s, "chk_cyc:");
        let has_c = self.reg();
        let _ = writeln!(s, "  {has_c} = call i1 @cune_cycle_stack_has(ptr %stack, i32 %depth, ptr %self)");
        let _ = writeln!(s, "  br i1 {has_c}, label %err_cyc, label %chk_deep");
        let _ = writeln!(s, "err_cyc:");
        let _ = writeln!(s, "  store ptr {cyc_err}, ptr %err_out");
        let _ = writeln!(s, "  ret i1 false");
        let _ = writeln!(s, "chk_deep:");
        let too_d = self.reg();
        let _ = writeln!(s, "  {too_d} = icmp sge i32 %depth, 64");
        let _ = writeln!(s, "  br i1 {too_d}, label %err_deep, label %go");
        let _ = writeln!(s, "err_deep:");
        let _ = writeln!(s, "  store ptr {deep_err}, ptr %err_out");
        let _ = writeln!(s, "  ret i1 false");
        let _ = writeln!(s, "go:");
        let sp = self.reg();
        let _ = writeln!(s, "  {sp} = getelementptr inbounds ptr, ptr %stack, i32 %depth");
        let _ = writeln!(s, "  store ptr %self, ptr {sp}");
        let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {lbrace})");
        let mut first = true;
        for f in c.header_fields.iter().chain(c.body_fields.iter()) {
            if !f.is_pub {
                continue;
            }
            if !first {
                let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {comma})");
            }
            first = false;
            let wire = self.emit_str_ptr(f.alias.as_deref().unwrap_or(&f.name));
            let _ = writeln!(s, "  call void @cune_sb_push_json_str(ptr %sb, ptr {wire})");
            let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {colon})");
            let (idx, ty) = self.class_field_idx[cn][&f.name].clone();
            let fp = self.reg();
            let fv = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr %self, i32 0, i32 {idx}");
            let _ = writeln!(s, "  {fv} = load {}, ptr {fp}", ty.ir_ty());
            self.emit_json_write_val(&mut s, &fv, &ty);
        }
        let _ = writeln!(s, "  call void @cune_sb_push(ptr %sb, ptr {rbrace})");
        let _ = writeln!(s, "  ret i1 true");
        let _ = writeln!(s, "}}\n");

        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_json_write(ptr %self) {{");
        let _ = writeln!(s, "entry:");
        let sb = self.reg();
        let st = self.reg();
        let eo = self.reg();
        let ok = self.reg();
        let _ = writeln!(s, "  {sb} = call ptr @cune_sb_new()");
        let _ = writeln!(s, "  {st} = alloca [64 x ptr]");
        let _ = writeln!(s, "  {eo} = alloca ptr");
        let _ = writeln!(s, "  store ptr null, ptr {eo}");
        let _ = writeln!(s, "  {ok} = call i1 @{cn}_json_write_inner(ptr %self, ptr {sb}, ptr {st}, i32 0, ptr {eo})");
        let _ = writeln!(s, "  br i1 {ok}, label %ok, label %fail");
        let _ = writeln!(s, "ok:");
        let res_s = self.reg();
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {res_s} = call ptr @cune_sb_take(ptr {sb})");
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {res_s}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "fail:");
        let _ = writeln!(s, "  %disc = call ptr @cune_sb_take(ptr {sb})");
        let em = self.reg();
        let e1 = self.reg();
        let rf = self.reg();
        let _ = writeln!(s, "  {em} = load ptr, ptr {eo}");
        let _ = writeln!(s, "  {e1} = insertvalue %CuneError zeroinitializer, ptr {em}, 0");
        let _ = writeln!(s, "  {rf} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e1}, 2");
        let _ = writeln!(s, "  ret %CuneRes_ptr {rf}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    pub(super) fn emit_json_write_val(&mut self, buf: &mut String, val: &str, ty: &LTy) {
        match ty {
            LTy::Int => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @cune_fmt_int(i64 {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {f})");
            }
            LTy::Float => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @cune_fmt_float(double {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {f})");
            }
            LTy::Bool => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @cune_fmt_bool(i1 zeroext {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {f})");
            }
            LTy::Str => {
                let _ = writeln!(buf, "  call void @cune_sb_push_json_str(ptr %sb, ptr {val})");
            }
            LTy::Enum(en) => {
                let f = self.reg();
                let _ = writeln!(buf, "  {f} = call ptr @{en}_name(i32 {val})");
                let _ = writeln!(buf, "  call void @cune_sb_push_json_str(ptr %sb, ptr {f})");
            }
            LTy::Class(sub) => {
                let nd = self.reg();
                let ok = self.reg();
                let tl = self.lbl("jwc_ok");
                let fl = self.lbl("jwc_fail");
                let _ = writeln!(buf, "  {nd} = add i32 %depth, 1");
                let _ = writeln!(buf, "  {ok} = call i1 @{sub}_json_write_inner(ptr {val}, ptr %sb, ptr %stack, i32 {nd}, ptr %err_out)");
                let _ = writeln!(buf, "  br i1 {ok}, label %{tl}, label %{fl}");
                let _ = writeln!(buf, "{fl}:");
                let _ = writeln!(buf, "  ret i1 false");
                let _ = writeln!(buf, "{tl}:");
            }
            LTy::Array(inner) => {
                let lb = self.emit_str_ptr("[");
                let rb = self.emit_str_ptr("]");
                let cm = self.emit_str_ptr(",");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {lb})");
                let len = self.reg();
                let ip = self.reg();
                let lp = self.lbl("jwa_lp");
                let bd = self.lbl("jwa_bd");
                let c_y = self.lbl("jwa_cm");
                let c_n = self.lbl("jwa_nc");
                let end = self.lbl("jwa_end");
                let _ = writeln!(buf, "  {len} = call i64 @cune_arr_len(ptr {val})");
                let _ = writeln!(buf, "  {ip} = alloca i64");
                let _ = writeln!(buf, "  store i64 0, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{lp}:");
                let iv = self.reg();
                let cmp = self.reg();
                let _ = writeln!(buf, "  {iv} = load i64, ptr {ip}");
                let _ = writeln!(buf, "  {cmp} = icmp slt i64 {iv}, {len}");
                let _ = writeln!(buf, "  br i1 {cmp}, label %{bd}, label %{end}");
                let _ = writeln!(buf, "{bd}:");
                let gt0 = self.reg();
                let _ = writeln!(buf, "  {gt0} = icmp sgt i64 {iv}, 0");
                let _ = writeln!(buf, "  br i1 {gt0}, label %{c_y}, label %{c_n}");
                let _ = writeln!(buf, "{c_y}:");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {cm})");
                let _ = writeln!(buf, "  br label %{c_n}");
                let _ = writeln!(buf, "{c_n}:");
                let data = self.reg();
                let ep = self.reg();
                let ev = self.reg();
                let _ = writeln!(buf, "  {data} = call ptr @cune_arr_data(ptr {val})");
                let _ = writeln!(buf, "  {ep} = getelementptr inbounds {}, ptr {data}, i64 {iv}", inner.ir_ty());
                let _ = writeln!(buf, "  {ev} = load {}, ptr {ep}", inner.ir_ty());
                self.emit_json_write_val(buf, &ev, inner);
                let nxt = self.reg();
                let _ = writeln!(buf, "  {nxt} = add i64 {iv}, 1");
                let _ = writeln!(buf, "  store i64 {nxt}, ptr {ip}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{end}:");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {rb})");
            }
            _ => {
                let ns = self.emit_str_ptr("null");
                let _ = writeln!(buf, "  call void @cune_sb_push(ptr %sb, ptr {ns})");
            }
        }
    }

    pub(super) fn emit_res_err(&mut self, buf: &mut String, msg_ptr: &str, obj: Option<&str>, parser: Option<&str>) {
        if let Some(o) = obj {
            let _ = writeln!(buf, "  call void @cune_release(ptr {o})");
        }
        if let Some(p) = parser {
            let _ = writeln!(buf, "  call void @cune_parser_free(ptr {p})");
        }
        let e = self.reg();
        let r = self.reg();
        let _ = writeln!(buf, "  {e} = insertvalue %CuneError zeroinitializer, ptr {msg_ptr}, 0");
        let _ = writeln!(buf, "  {r} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e}, 2");
        let _ = writeln!(buf, "  ret %CuneRes_ptr {r}");
    }

    fn emit_send_dup_field_in_place(&mut self, buf: &mut String, fp: &str, ty: &LTy) {
        match ty {
            LTy::Str | LTy::Path => {
                let v = self.reg();
                let dup = self.reg();
                let _ = writeln!(buf, "  {v} = load ptr, ptr {fp}");
                let _ = writeln!(buf, "  {dup} = call ptr @cune_str_dup_owned(ptr {v})");
                let _ = writeln!(buf, "  store ptr {dup}, ptr {fp}");
            }
            LTy::Error => {
                let ev = self.reg();
                let msg = self.reg();
                let dup = self.reg();
                let err = self.reg();
                let _ = writeln!(buf, "  {ev} = load %CuneError, ptr {fp}");
                let _ = writeln!(buf, "  {msg} = extractvalue %CuneError {ev}, 0");
                let _ = writeln!(buf, "  {dup} = call ptr @cune_str_dup_owned(ptr {msg})");
                let _ = writeln!(buf, "  {err} = insertvalue %CuneError {ev}, ptr {dup}, 0");
                let _ = writeln!(buf, "  store %CuneError {err}, ptr {fp}");
            }
            LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Str | LTy::Path) => {
                let optv = self.reg();
                let has = self.reg();
                let raw = self.reg();
                let sel = self.reg();
                let dup = self.reg();
                let nv = self.reg();
                let _ = writeln!(buf, "  {optv} = load %CuneOpt_ptr, ptr {fp}");
                let _ = writeln!(buf, "  {has} = extractvalue %CuneOpt_ptr {optv}, 0");
                let _ = writeln!(buf, "  {raw} = extractvalue %CuneOpt_ptr {optv}, 1");
                let _ = writeln!(buf, "  {sel} = select i1 {has}, ptr {raw}, ptr null");
                let _ = writeln!(buf, "  {dup} = call ptr @cune_str_dup_owned(ptr {sel})");
                let _ = writeln!(buf, "  {nv} = insertvalue %CuneOpt_ptr {optv}, ptr {dup}, 1");
                let _ = writeln!(buf, "  store %CuneOpt_ptr {nv}, ptr {fp}");
            }
            _ => {}
        }
    }

    fn emit_send_free_field(&mut self, buf: &mut String, fp: &str, ty: &LTy) {
        match ty {
            LTy::Str | LTy::Path => {
                let v = self.reg();
                let _ = writeln!(buf, "  {v} = load ptr, ptr {fp}");
                let _ = writeln!(buf, "  call void @cune_str_free_owned(ptr {v})");
            }
            LTy::Error => {
                let ev = self.reg();
                let msg = self.reg();
                let _ = writeln!(buf, "  {ev} = load %CuneError, ptr {fp}");
                let _ = writeln!(buf, "  {msg} = extractvalue %CuneError {ev}, 0");
                let _ = writeln!(buf, "  call void @cune_str_free_owned(ptr {msg})");
            }
            LTy::Opt(inner) if matches!(inner.as_ref(), LTy::Str | LTy::Path) => {
                let optv = self.reg();
                let has = self.reg();
                let raw = self.reg();
                let sel = self.reg();
                let _ = writeln!(buf, "  {optv} = load %CuneOpt_ptr, ptr {fp}");
                let _ = writeln!(buf, "  {has} = extractvalue %CuneOpt_ptr {optv}, 0");
                let _ = writeln!(buf, "  {raw} = extractvalue %CuneOpt_ptr {optv}, 1");
                let _ = writeln!(buf, "  {sel} = select i1 {has}, ptr {raw}, ptr null");
                let _ = writeln!(buf, "  call void @cune_str_free_owned(ptr {sel})");
            }
            _ => {}
        }
    }

    pub(super) fn emit_json_read_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let is_send = self.has_concurrency && self.sendable_classes.contains(&cn);
        let size = self.class_sizes[&cn];
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_json_read(ptr %input, i1 %strict) {{");
        let _ = writeln!(s, "entry:");
        let p = self.reg();
        let okp = self.reg();
        let _ = writeln!(s, "  {p} = call ptr @cune_parser_new(ptr %input)");
        let _ = writeln!(s, "  {okp} = alloca i1");
        let st = self.reg();
        let _ = writeln!(s, "  {st} = call i1 @cune_json_expect_obj_start(ptr {p})");
        let _ = writeln!(s, "  br i1 {st}, label %init, label %bad_obj");
        let _ = writeln!(s, "bad_obj:");
        let msg_obj = self.emit_str_ptr("expected JSON object");
        self.emit_res_err(&mut s, &msg_obj, None, Some(&p));

        let _ = writeln!(s, "init:");
        let obj = self.reg();
        let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        let mut seen = Vec::new();
        let mut seen_c = Vec::new();
        let mut seen_s = Vec::new();
        for f in &fields {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let sp = self.reg();
            let scp = self.reg();
            let ssp = self.reg();
            let _ = writeln!(s, "  {sp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {sp}");
            let _ = writeln!(s, "  {scp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {scp}");
            let _ = writeln!(s, "  {ssp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {ssp}");
            seen.push(sp);
            seen_c.push(scp);
            seen_s.push(ssp);
            if let Some(def) = &f.default {
                let fp = self.reg();
                let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
                self.emit_default_value(&mut s, &fp, &ty, def);
                if is_send {
                    self.emit_send_dup_field_in_place(&mut s, &fp, &ty);
                }
            }
        }
        let _ = writeln!(s, "  br label %loop");
        let _ = writeln!(s, "loop:");
        let at_end = self.reg();
        let _ = writeln!(s, "  {at_end} = call i1 @cune_json_at_obj_end(ptr {p})");
        let _ = writeln!(s, "  br i1 {at_end}, label %done, label %read_key");
        let _ = writeln!(s, "read_key:");
        let key = self.reg();
        let kok = self.reg();
        let _ = writeln!(s, "  {key} = call ptr @cune_json_parse_str(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {kok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {kok}, label %read_col, label %bad_key");
        let _ = writeln!(s, "bad_key:");
        let mk = self.emit_str_ptr("invalid JSON key");
        self.emit_res_err(&mut s, &mk, Some(&obj), Some(&p));
        let _ = writeln!(s, "read_col:");
        let cok = self.reg();
        let _ = writeln!(s, "  {cok} = call i1 @cune_json_expect_colon(ptr {p})");
        let _ = writeln!(s, "  br i1 {cok}, label %dispatch_0, label %bad_col");
        let _ = writeln!(s, "bad_col:");
        let mc = self.emit_str_ptr("expected ':'");
        self.emit_res_err(&mut s, &mc, Some(&obj), Some(&p));

        for (fi, f) in fields.iter().enumerate() {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let _ = writeln!(s, "dispatch_{fi}:");
            let next_lbl = if fi + 1 < fields.len() { format!("dispatch_{}", fi + 1) } else { "unmatched".into() };
            let match_lbl = self.lbl("fmatch");
            if let Some(alias) = &f.alias {
                let ap = self.emit_str_ptr(alias);
                let eq = self.reg();
                let _ = writeln!(s, "  {eq} = call i1 @cune_str_eq(ptr {key}, ptr {ap})");
                let _ = writeln!(s, "  br i1 {eq}, label %{match_lbl}, label %{next_lbl}");
            } else {
                let snake = Self::camel_to_snake(&f.name);
                let cp = self.emit_str_ptr(&f.name);
                let eqc = self.reg();
                let _ = writeln!(s, "  {eqc} = call i1 @cune_str_eq(ptr {key}, ptr {cp})");
                if snake != f.name {
                    let sp = self.emit_str_ptr(&snake);
                    let eqs = self.reg();
                    let any = self.reg();
                    let dup_chk = self.lbl("dup_chk");
                    let dup_err = self.lbl("dup_err");
                    let _ = writeln!(s, "  {eqs} = call i1 @cune_str_eq(ptr {key}, ptr {sp})");
                    let _ = writeln!(s, "  {any} = or i1 {eqc}, {eqs}");
                    let _ = writeln!(s, "  br i1 {any}, label %{dup_chk}, label %{next_lbl}");
                    let _ = writeln!(s, "{dup_chk}:");
                    let sc_y = self.lbl("sc_y");
                    let sc_n = self.lbl("sc_n");
                    let sc_d = self.lbl("sc_d");
                    let _ = writeln!(s, "  br i1 {eqc}, label %{sc_y}, label %{sc_n}");
                    let _ = writeln!(s, "{sc_y}:");
                    let _ = writeln!(s, "  store i1 true, ptr {}", seen_c[fi]);
                    let _ = writeln!(s, "  br label %{sc_d}");
                    let _ = writeln!(s, "{sc_n}:");
                    let _ = writeln!(s, "  store i1 true, ptr {}", seen_s[fi]);
                    let _ = writeln!(s, "  br label %{sc_d}");
                    let _ = writeln!(s, "{sc_d}:");
                    let vc = self.reg();
                    let vs = self.reg();
                    let both = self.reg();
                    let _ = writeln!(s, "  {vc} = load i1, ptr {}", seen_c[fi]);
                    let _ = writeln!(s, "  {vs} = load i1, ptr {}", seen_s[fi]);
                    let _ = writeln!(s, "  {both} = and i1 {vc}, {vs}");
                    let _ = writeln!(s, "  br i1 {both}, label %{dup_err}, label %{match_lbl}");
                    let _ = writeln!(s, "{dup_err}:");
                    let md = self.emit_str_ptr("duplicate key: both camelCase and snake_case present");
                    self.emit_res_err(&mut s, &md, Some(&obj), Some(&p));
                } else {
                    let _ = writeln!(s, "  br i1 {eqc}, label %{match_lbl}, label %{next_lbl}");
                }
            }
            let _ = writeln!(s, "{match_lbl}:");
            let _ = writeln!(s, "  store i1 true, ptr {}", seen[fi]);
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            let is_null = self.reg();
            let _ = writeln!(s, "  {is_null} = call i1 @cune_json_consume_null(ptr {p})");
            match ty {
                LTy::Opt(inner) => {
                    let ny = self.lbl("opt_null");
                    let nn = self.lbl("opt_val");
                    let _ = writeln!(s, "  br i1 {is_null}, label %{ny}, label %{nn}");
                    let _ = writeln!(s, "{ny}:");
                    if matches!(inner.as_ref(), LTy::Class(_)) {
                        let snippet = self.fmt_link_opt_class_field(&fp, "zeroinitializer");
                        s.push_str(&snippet);
                    } else {
                        if is_send && matches!(inner.as_ref(), LTy::Str | LTy::Path) {
                            self.emit_send_free_field(&mut s, &fp, &LTy::Opt(inner.clone()));
                        }
                        let _ = writeln!(s, "  store {} zeroinitializer, ptr {fp}", LTy::Opt(inner.clone()).ir_ty());
                    }
                    let _ = writeln!(s, "  br label %loop");
                    let _ = writeln!(s, "{nn}:");
                    let tmp = self.reg();
                    let _ = writeln!(s, "  {tmp} = alloca {}", inner.ir_ty());
                    let _ = writeln!(s, "  store {} zeroinitializer, ptr {tmp}", inner.ir_ty());
                    let dup_opt_str = is_send && matches!(inner.as_ref(), LTy::Str | LTy::Path);
                    self.emit_json_parse_into(&mut s, &p, &okp, &tmp, &inner, &obj, dup_opt_str, false);
                    let iv = self.reg();
                    let o1 = self.reg();
                    let o2 = self.reg();
                    let opt_ir = LTy::Opt(inner.clone()).ir_ty();
                    let _ = writeln!(s, "  {iv} = load {}, ptr {tmp}", inner.ir_ty());
                    let _ = writeln!(s, "  {o1} = insertvalue {opt_ir} zeroinitializer, i1 true, 0");
                    let _ = writeln!(s, "  {o2} = insertvalue {opt_ir} {o1}, {} {iv}, 1", inner.ir_ty());
                    if matches!(inner.as_ref(), LTy::Class(_)) {
                        let snippet = self.fmt_link_opt_class_field(&fp, &o2);
                        s.push_str(&snippet);
                        let _ = writeln!(s, "  call void @cune_release(ptr {iv})");
                    } else {
                        if dup_opt_str {
                            self.emit_send_free_field(&mut s, &fp, &LTy::Opt(inner.clone()));
                        }
                        let _ = writeln!(s, "  store {opt_ir} {o2}, ptr {fp}");
                    }
                }
                _ => {
                    let ny = self.lbl("nonnull_err");
                    let nn = self.lbl("nonnull_ok");
                    let _ = writeln!(s, "  br i1 {is_null}, label %{ny}, label %{nn}");
                    let _ = writeln!(s, "{ny}:");
                    let mn = self.emit_str_ptr(&format!("null not allowed for non-optional field '{}'", f.name));
                    self.emit_res_err(&mut s, &mn, Some(&obj), Some(&p));
                    let _ = writeln!(s, "{nn}:");
                    self.emit_json_parse_into(&mut s, &p, &okp, &fp, &ty, &obj, is_send, is_send);
                }
            }
            let _ = writeln!(s, "  br label %loop");
        }

        if fields.is_empty() {
            let _ = writeln!(s, "dispatch_0:");
            let _ = writeln!(s, "  br label %unmatched");
        }
        let _ = writeln!(s, "unmatched:");
        let _ = writeln!(s, "  br i1 %strict, label %strict_err, label %skip_val");
        let _ = writeln!(s, "strict_err:");
        let ms = self.emit_str_ptr("unexpected key in strict JSON mode");
        self.emit_res_err(&mut s, &ms, Some(&obj), Some(&p));
        let _ = writeln!(s, "skip_val:");
        let sv = self.reg();
        let sok = self.reg();
        let _ = writeln!(s, "  {sv} = call ptr @cune_json_skip_value(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {sok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {sok}, label %loop, label %bad_val");
        let _ = writeln!(s, "bad_val:");
        let mv = self.emit_str_ptr("invalid JSON value");
        self.emit_res_err(&mut s, &mv, Some(&obj), Some(&p));

        let _ = writeln!(s, "done:");
        let perr = self.reg();
        let perr_l = self.lbl("perr_y");
        let perr_ok = self.lbl("perr_n");
        let _ = writeln!(s, "  {perr} = call i1 @cune_parser_had_error(ptr {p})");
        let _ = writeln!(s, "  br i1 {perr}, label %{perr_l}, label %{perr_ok}");
        let _ = writeln!(s, "{perr_l}:");
        let mp = self.emit_str_ptr("truncated or malformed JSON");
        self.emit_res_err(&mut s, &mp, Some(&obj), Some(&p));
        let _ = writeln!(s, "{perr_ok}:");
        for (fi, f) in fields.iter().enumerate() {
            let (_, ty) = self.class_field_idx[&cn][&f.name].clone();
            if f.default.is_none() && !matches!(ty, LTy::Opt(_)) {
                let sv = self.reg();
                let ml = self.lbl("miss_err");
                let ok_l = self.lbl("miss_ok");
                let _ = writeln!(s, "  {sv} = load i1, ptr {}", seen[fi]);
                let _ = writeln!(s, "  br i1 {sv}, label %{ok_l}, label %{ml}");
                let _ = writeln!(s, "{ml}:");
                let mm = self.emit_str_ptr(&format!("missing required field '{}'", f.name));
                self.emit_res_err(&mut s, &mm, Some(&obj), Some(&p));
                let _ = writeln!(s, "{ok_l}:");
            }
        }
        let _ = writeln!(s, "  call void @cune_parser_free(ptr {p})");
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {obj}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    pub(super) fn emit_json_parse_into(
        &mut self,
        buf: &mut String,
        p: &str,
        okp: &str,
        dst: &str,
        ty: &LTy,
        obj: &str,
        dup_str: bool,
        free_old: bool,
    ) {
        let ok_l = self.lbl("jp_ok");
        let fl_l = self.lbl("jp_fl");
        match ty {
            LTy::Int => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call i64 @cune_json_parse_int(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected int");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  store i64 {v}, ptr {dst}");
            }
            LTy::Float => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call double @cune_json_parse_float(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected float");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  store double {v}, ptr {dst}");
            }
            LTy::Bool => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call i1 @cune_json_parse_bool(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected bool");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  store i1 {v}, ptr {dst}");
            }
            LTy::Str => {
                let v = self.reg();
                let ok = self.reg();
                let _ = writeln!(buf, "  {v} = call ptr @cune_json_parse_str(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {ok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {ok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected string");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                if dup_str {
                    if free_old {
                        let old = self.reg();
                        let _ = writeln!(buf, "  {old} = load ptr, ptr {dst}");
                        let _ = writeln!(buf, "  call void @cune_str_free_owned(ptr {old})");
                    }
                    let dup = self.reg();
                    let _ = writeln!(buf, "  {dup} = call ptr @cune_str_dup_owned(ptr {v})");
                    let _ = writeln!(buf, "  store ptr {dup}, ptr {dst}");
                } else {
                    let _ = writeln!(buf, "  store ptr {v}, ptr {dst}");
                }
            }
            LTy::Class(sub) => {
                let sub_s = self.reg();
                let sok = self.reg();
                let sr = self.reg();
                let rok = self.reg();
                let sv = self.reg();
                let fl2 = self.lbl("sub_fl");
                let ok2 = self.lbl("sub_ok");
                let _ = writeln!(buf, "  {sub_s} = call ptr @cune_json_skip_value(ptr {p}, ptr {okp})");
                let _ = writeln!(buf, "  {sok} = load i1, ptr {okp}");
                let _ = writeln!(buf, "  br i1 {sok}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("invalid nested object");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let _ = writeln!(buf, "  {sr} = call %CuneRes_ptr @{sub}_json_read(ptr {sub_s}, i1 false)");
                let _ = writeln!(buf, "  {rok} = extractvalue %CuneRes_ptr {sr}, 0");
                let _ = writeln!(buf, "  br i1 {rok}, label %{ok2}, label %{fl2}");
                let _ = writeln!(buf, "{fl2}:");
                let e = self.reg();
                let _ = writeln!(buf, "  {e} = extractvalue %CuneRes_ptr {sr}, 2");
                let _ = writeln!(buf, "  call void @cune_release(ptr {obj})");
                let _ = writeln!(buf, "  call void @cune_parser_free(ptr {p})");
                let rf = self.reg();
                let _ = writeln!(buf, "  {rf} = insertvalue %CuneRes_ptr zeroinitializer, %CuneError {e}, 2");
                let _ = writeln!(buf, "  ret %CuneRes_ptr {rf}");
                let _ = writeln!(buf, "{ok2}:");
                let _ = writeln!(buf, "  {sv} = extractvalue %CuneRes_ptr {sr}, 1");
                let _ = writeln!(buf, "  call void @cune_link_field(ptr {dst}, ptr {sv})");
                let _ = writeln!(buf, "  call void @cune_release(ptr {sv})");
            }
            LTy::Array(inner) => {
                let st = self.reg();
                let lp = self.lbl("ja_lp");
                let bd = self.lbl("ja_bd");
                let end = self.lbl("ja_end");
                let _ = writeln!(buf, "  {st} = call i1 @cune_json_expect_arr_start(ptr {p})");
                let _ = writeln!(buf, "  br i1 {st}, label %{ok_l}, label %{fl_l}");
                let _ = writeln!(buf, "{fl_l}:");
                let m = self.emit_str_ptr("expected array");
                self.emit_res_err(buf, &m, Some(obj), Some(p));
                let _ = writeln!(buf, "{ok_l}:");
                let arr = self.reg();
                let old_arr = self.reg();
                if matches!(inner.as_ref(), LTy::Class(_) | LTy::Trait(_) | LTy::Fn { .. }) {
                    let _ = writeln!(buf, "  {arr} = call ptr @cune_arr_new_obj()");
                    let _ = writeln!(buf, "  call void @cune_arr_heap_attach(ptr {arr})");
                } else if matches!(inner.as_ref(), LTy::Array(_)) {
                    let _ = writeln!(buf, "  {arr} = call ptr @cune_arr_new_arr()");
                } else {
                    let _ = writeln!(buf, "  {arr} = call ptr @cune_arr_new(i64 {})", inner.size_bytes());
                }
                let _ = writeln!(buf, "  {old_arr} = load ptr, ptr {dst}");
                let _ = writeln!(buf, "  call void @cune_arr_free(ptr {old_arr})");
                let _ = writeln!(buf, "  store ptr {arr}, ptr {dst}");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{lp}:");
                let ae = self.reg();
                let _ = writeln!(buf, "  {ae} = call i1 @cune_json_at_arr_end(ptr {p})");
                let _ = writeln!(buf, "  br i1 {ae}, label %{end}, label %{bd}");
                let _ = writeln!(buf, "{bd}:");
                let tmp = self.reg();
                let _ = writeln!(buf, "  {tmp} = alloca {}", inner.ir_ty());
                let _ = writeln!(buf, "  store {} zeroinitializer, ptr {tmp}", inner.ir_ty());
                self.emit_json_parse_into(buf, p, okp, &tmp, inner, obj, false, false);
                let _ = writeln!(buf, "  call void @cune_arr_push_raw(ptr {arr}, ptr {tmp})");
                let _ = writeln!(buf, "  br label %{lp}");
                let _ = writeln!(buf, "{end}:");
                let aerr = self.reg();
                let aerr_l = self.lbl("ja_err");
                let aok_l = self.lbl("ja_ok");
                let _ = writeln!(buf, "  {aerr} = call i1 @cune_parser_had_error(ptr {p})");
                let _ = writeln!(buf, "  br i1 {aerr}, label %{aerr_l}, label %{aok_l}");
                let _ = writeln!(buf, "{aerr_l}:");
                let am = self.emit_str_ptr("truncated or malformed JSON array");
                self.emit_res_err(buf, &am, Some(obj), Some(p));
                let _ = writeln!(buf, "{aok_l}:");
            }
            _ => {
                let sv = self.reg();
                let _ = writeln!(buf, "  {sv} = call ptr @cune_json_skip_value(ptr {p}, ptr {okp})");
            }
        }
    }

    pub(super) fn emit_toml_read_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let is_send = self.has_concurrency && self.sendable_classes.contains(&cn);
        let size = self.class_sizes[&cn];
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_toml_read(ptr %input, i1 %strict) {{");
        let _ = writeln!(s, "entry:");
        let p = self.reg();
        let okp = self.reg();
        let obj = self.reg();
        let _ = writeln!(s, "  {p} = call ptr @cune_parser_new(ptr %input)");
        let _ = writeln!(s, "  {okp} = alloca i1");
        let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        let mut seen = Vec::new();
        let mut seen_c = Vec::new();
        let mut seen_s = Vec::new();
        for f in &fields {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let sp = self.reg();
            let scp = self.reg();
            let ssp = self.reg();
            let _ = writeln!(s, "  {sp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {sp}");
            let _ = writeln!(s, "  {scp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {scp}");
            let _ = writeln!(s, "  {ssp} = alloca i1");
            let _ = writeln!(s, "  store i1 false, ptr {ssp}");
            seen.push(sp);
            seen_c.push(scp);
            seen_s.push(ssp);
            if let Some(def) = &f.default {
                let fp = self.reg();
                let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
                self.emit_default_value(&mut s, &fp, &ty, def);
                if is_send {
                    self.emit_send_dup_field_in_place(&mut s, &fp, &ty);
                }
            }
        }
        let _ = writeln!(s, "  br label %loop");
        let _ = writeln!(s, "loop:");
        let key = self.reg();
        let kok = self.reg();
        let _ = writeln!(s, "  {key} = call ptr @cune_toml_next_key(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {kok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {kok}, label %chk_eof, label %bad_key");
        let _ = writeln!(s, "bad_key:");
        let mk = self.emit_str_ptr("invalid TOML key");
        self.emit_res_err(&mut s, &mk, Some(&obj), Some(&p));
        let _ = writeln!(s, "chk_eof:");
        let is_e = self.reg();
        let _ = writeln!(s, "  {is_e} = icmp eq ptr {key}, null");
        let _ = writeln!(s, "  br i1 {is_e}, label %done, label %dispatch_0");

        for (fi, f) in fields.iter().enumerate() {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let _ = writeln!(s, "dispatch_{fi}:");
            let next_lbl = if fi + 1 < fields.len() { format!("dispatch_{}", fi + 1) } else { "unmatched".into() };
            let match_lbl = self.lbl("tmatch");
            if let Some(alias) = &f.alias {
                let ap = self.emit_str_ptr(alias);
                let eq = self.reg();
                let _ = writeln!(s, "  {eq} = call i1 @cune_str_eq(ptr {key}, ptr {ap})");
                let _ = writeln!(s, "  br i1 {eq}, label %{match_lbl}, label %{next_lbl}");
            } else {
                let snake = Self::camel_to_snake(&f.name);
                let cp = self.emit_str_ptr(&f.name);
                let eqc = self.reg();
                let _ = writeln!(s, "  {eqc} = call i1 @cune_str_eq(ptr {key}, ptr {cp})");
                if snake != f.name {
                    let sp = self.emit_str_ptr(&snake);
                    let eqs = self.reg();
                    let any = self.reg();
                    let _ = writeln!(s, "  {eqs} = call i1 @cune_str_eq(ptr {key}, ptr {sp})");
                    let _ = writeln!(s, "  {any} = or i1 {eqc}, {eqs}");
                    let _ = writeln!(s, "  br i1 {any}, label %{match_lbl}, label %{next_lbl}");
                } else {
                    let _ = writeln!(s, "  br i1 {eqc}, label %{match_lbl}, label %{next_lbl}");
                }
            }
            let _ = writeln!(s, "{match_lbl}:");
            let _ = writeln!(s, "  store i1 true, ptr {}", seen[fi]);
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            if let LTy::Opt(inner) = &ty {
                let tmp = self.reg();
                let _ = writeln!(s, "  {tmp} = alloca {}", inner.ir_ty());
                let _ = writeln!(s, "  store {} zeroinitializer, ptr {tmp}", inner.ir_ty());
                let dup_opt_str = is_send && matches!(inner.as_ref(), LTy::Str | LTy::Path);
                self.emit_json_parse_into(&mut s, &p, &okp, &tmp, inner, &obj, dup_opt_str, false);
                let iv = self.reg();
                let o1 = self.reg();
                let o2 = self.reg();
                let opt_ir = ty.ir_ty();
                let _ = writeln!(s, "  {iv} = load {}, ptr {tmp}", inner.ir_ty());
                let _ = writeln!(s, "  {o1} = insertvalue {opt_ir} zeroinitializer, i1 true, 0");
                let _ = writeln!(s, "  {o2} = insertvalue {opt_ir} {o1}, {} {iv}, 1", inner.ir_ty());
                if matches!(inner.as_ref(), LTy::Class(_)) {
                    let snippet = self.fmt_link_opt_class_field(&fp, &o2);
                    s.push_str(&snippet);
                    let _ = writeln!(s, "  call void @cune_release(ptr {iv})");
                } else {
                    if dup_opt_str {
                        self.emit_send_free_field(&mut s, &fp, &ty);
                    }
                    let _ = writeln!(s, "  store {opt_ir} {o2}, ptr {fp}");
                }
            } else {
                self.emit_json_parse_into(&mut s, &p, &okp, &fp, &ty, &obj, is_send, is_send);
            }
            let _ = writeln!(s, "  call void @cune_toml_skip_line(ptr {p})");
            let _ = writeln!(s, "  br label %loop");
        }
        if fields.is_empty() {
            let _ = writeln!(s, "dispatch_0:");
            let _ = writeln!(s, "  br label %unmatched");
        }
        let _ = writeln!(s, "unmatched:");
        let _ = writeln!(s, "  br i1 %strict, label %strict_err, label %skip");
        let _ = writeln!(s, "strict_err:");
        let ms = self.emit_str_ptr("unexpected key in strict TOML mode");
        self.emit_res_err(&mut s, &ms, Some(&obj), Some(&p));
        let _ = writeln!(s, "skip:");
        let _ = writeln!(s, "  call void @cune_toml_skip_line(ptr {p})");
        let _ = writeln!(s, "  br label %loop");
        let _ = writeln!(s, "done:");
        let perr = self.reg();
        let perr_l = self.lbl("perr_y");
        let perr_ok = self.lbl("perr_n");
        let _ = writeln!(s, "  {perr} = call i1 @cune_parser_had_error(ptr {p})");
        let _ = writeln!(s, "  br i1 {perr}, label %{perr_l}, label %{perr_ok}");
        let _ = writeln!(s, "{perr_l}:");
        let mp = self.emit_str_ptr("truncated or malformed JSON");
        self.emit_res_err(&mut s, &mp, Some(&obj), Some(&p));
        let _ = writeln!(s, "{perr_ok}:");
        for (fi, f) in fields.iter().enumerate() {
            let (_, ty) = self.class_field_idx[&cn][&f.name].clone();
            if f.default.is_none() && !matches!(ty, LTy::Opt(_)) {
                let sv = self.reg();
                let ml = self.lbl("tmiss");
                let ok_l = self.lbl("tok");
                let _ = writeln!(s, "  {sv} = load i1, ptr {}", seen[fi]);
                let _ = writeln!(s, "  br i1 {sv}, label %{ok_l}, label %{ml}");
                let _ = writeln!(s, "{ml}:");
                let mm = self.emit_str_ptr(&format!("missing required field '{}'", f.name));
                self.emit_res_err(&mut s, &mm, Some(&obj), Some(&p));
                let _ = writeln!(s, "{ok_l}:");
            }
        }
        let _ = writeln!(s, "  call void @cune_parser_free(ptr {p})");
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {obj}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    pub(super) fn emit_csv_read_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let is_send = self.has_concurrency && self.sendable_classes.contains(&cn);
        let size = self.class_sizes[&cn];
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_csv_read(ptr %input) {{");
        let _ = writeln!(s, "entry:");
        let p = self.reg();
        let okp = self.reg();
        let rows = self.reg();
        let _ = writeln!(s, "  {p} = call ptr @cune_parser_new(ptr %input)");
        let _ = writeln!(s, "  {okp} = alloca i1");
        let _ = writeln!(s, "  {rows} = call ptr @cune_arr_new_obj()");
        let hdr = self.reg();
        let hok = self.reg();
        let _ = writeln!(s, "  {hdr} = call ptr @cune_csv_parse_row(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {hok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {hok}, label %hdr_ok, label %bad_hdr");
        let _ = writeln!(s, "bad_hdr:");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {rows})");
        let mh = self.emit_str_ptr("invalid CSV header");
        self.emit_res_err(&mut s, &mh, None, Some(&p));
        let _ = writeln!(s, "hdr_ok:");
        let h_null = self.reg();
        let _ = writeln!(s, "  {h_null} = icmp eq ptr {hdr}, null");
        let _ = writeln!(s, "  br i1 {h_null}, label %ret_ok, label %map_hdr");

        let _ = writeln!(s, "map_hdr:");
        let cmap = self.reg();
        let hlen = self.reg();
        let hdata = self.reg();
        let _ = writeln!(s, "  {cmap} = alloca [64 x i64]");
        let _ = writeln!(s, "  {hlen} = call i64 @cune_arr_len(ptr {hdr})");
        let _ = writeln!(s, "  {hdata} = call ptr @cune_arr_data(ptr {hdr})");
        let mut col_idx = Vec::new();
        for _f in &fields {
            let cp = self.reg();
            let _ = writeln!(s, "  {cp} = alloca i64");
            let _ = writeln!(s, "  store i64 -1, ptr {cp}");
            col_idx.push(cp);
        }
        let hi = self.reg();
        let _ = writeln!(s, "  {hi} = alloca i64");
        let _ = writeln!(s, "  store i64 0, ptr {hi}");
        let _ = writeln!(s, "  br label %hlp");
        let _ = writeln!(s, "hlp:");
        let hiv = self.reg();
        let hcmp = self.reg();
        let _ = writeln!(s, "  {hiv} = load i64, ptr {hi}");
        let _ = writeln!(s, "  {hcmp} = icmp slt i64 {hiv}, {hlen}");
        let _ = writeln!(s, "  br i1 {hcmp}, label %hbd, label %hend");
        let _ = writeln!(s, "hbd:");
        let hep = self.reg();
        let hstr = self.reg();
        let _ = writeln!(s, "  {hep} = getelementptr inbounds ptr, ptr {hdata}, i64 {hiv}");
        let _ = writeln!(s, "  {hstr} = load ptr, ptr {hep}");
        for (fi, f) in fields.iter().enumerate() {
            let w = self.emit_str_ptr(f.alias.as_deref().unwrap_or(&f.name));
            let eq = self.reg();
            let my = self.lbl("hmatch");
            let mn = self.lbl("hnext");
            let _ = writeln!(s, "  {eq} = call i1 @cune_str_eq(ptr {hstr}, ptr {w})");
            let _ = writeln!(s, "  br i1 {eq}, label %{my}, label %{mn}");
            let _ = writeln!(s, "{my}:");
            let _ = writeln!(s, "  store i64 {hiv}, ptr {}", col_idx[fi]);
            let _ = writeln!(s, "  br label %{mn}");
            let _ = writeln!(s, "{mn}:");
        }
        let hn = self.reg();
        let _ = writeln!(s, "  {hn} = add i64 {hiv}, 1");
        let _ = writeln!(s, "  store i64 {hn}, ptr {hi}");
        let _ = writeln!(s, "  br label %hlp");
        let _ = writeln!(s, "hend:");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {hdr})");
        let _ = writeln!(s, "  br label %row_lp");

        let _ = writeln!(s, "row_lp:");
        let row = self.reg();
        let rok = self.reg();
        let _ = writeln!(s, "  {row} = call ptr @cune_csv_parse_row(ptr {p}, ptr {okp})");
        let _ = writeln!(s, "  {rok} = load i1, ptr {okp}");
        let _ = writeln!(s, "  br i1 {rok}, label %row_chk, label %bad_row");
        let _ = writeln!(s, "bad_row:");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {rows})");
        let mr = self.emit_str_ptr("invalid CSV row");
        self.emit_res_err(&mut s, &mr, None, Some(&p));
        let _ = writeln!(s, "row_chk:");
        let r_null = self.reg();
        let _ = writeln!(s, "  {r_null} = icmp eq ptr {row}, null");
        let _ = writeln!(s, "  br i1 {r_null}, label %ret_ok, label %row_bd");
        let _ = writeln!(s, "row_bd:");
        let obj = self.reg();
        let rlen = self.reg();
        let rdata = self.reg();
        let _ = writeln!(s, "  {obj} = call ptr @cune_alloc_obj(i64 {size}, ptr @{cn}_DESC)");
        for f in &fields {
            if let Some(def) = &f.default {
                let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
                let fp = self.reg();
                let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
                self.emit_default_value(&mut s, &fp, &ty, def);
                if is_send {
                    self.emit_send_dup_field_in_place(&mut s, &fp, &ty);
                }
            }
        }
        let _ = writeln!(s, "  {rlen} = call i64 @cune_arr_len(ptr {row})");
        let _ = writeln!(s, "  {rdata} = call ptr @cune_arr_data(ptr {row})");
        for (fi, f) in fields.iter().enumerate() {
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let fp = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            let ci = self.reg();
            let ge0 = self.reg();
            let ltr = self.reg();
            let inb = self.reg();
            let cy = self.lbl("cf_y");
            let cn_l = self.lbl("cf_n");
            let _ = writeln!(s, "  {ci} = load i64, ptr {}", col_idx[fi]);
            let _ = writeln!(s, "  {ge0} = icmp sge i64 {ci}, 0");
            let _ = writeln!(s, "  {ltr} = icmp slt i64 {ci}, {rlen}");
            let _ = writeln!(s, "  {inb} = and i1 {ge0}, {ltr}");
            let _ = writeln!(s, "  br i1 {inb}, label %{cy}, label %{cn_l}");
            let _ = writeln!(s, "{cy}:");
            let cep = self.reg();
            let cell = self.reg();
            let _ = writeln!(s, "  {cep} = getelementptr inbounds ptr, ptr {rdata}, i64 {ci}");
            let _ = writeln!(s, "  {cell} = load ptr, ptr {cep}");
            match ty {
                LTy::Int => {
                    let tp = self.reg();
                    let v = self.reg();
                    let pok = self.reg();
                    let pl_ok = self.lbl("ci_ok");
                    let pl_err = self.lbl("ci_err");
                    let _ = writeln!(s, "  {tp} = alloca i1");
                    let _ = writeln!(s, "  store i1 false, ptr {tp}");
                    let _ = writeln!(s, "  {v} = call i64 @cune_parse_int_raw(ptr {cell}, ptr {tp})");
                    let _ = writeln!(s, "  {pok} = load i1, ptr {tp}");
                    let _ = writeln!(s, "  br i1 {pok}, label %{pl_ok}, label %{pl_err}");
                    let _ = writeln!(s, "{pl_err}:");
                    let _ = writeln!(s, "  call void @cune_arr_free(ptr {row})");
                    let _ = writeln!(s, "  call void @cune_arr_free(ptr {rows})");
                    let em = self.emit_str_ptr(&format!("invalid int in CSV column '{}'", f.name));
                    self.emit_res_err(&mut s, &em, Some(&obj), Some(&p));
                    let _ = writeln!(s, "{pl_ok}:");
                    let _ = writeln!(s, "  store i64 {v}, ptr {fp}");
                }
                LTy::Float => {
                    let tp = self.reg();
                    let v = self.reg();
                    let pok = self.reg();
                    let pl_ok = self.lbl("cf_ok");
                    let pl_err = self.lbl("cf_err");
                    let _ = writeln!(s, "  {tp} = alloca i1");
                    let _ = writeln!(s, "  store i1 false, ptr {tp}");
                    let _ = writeln!(s, "  {v} = call double @cune_parse_float_raw(ptr {cell}, ptr {tp})");
                    let _ = writeln!(s, "  {pok} = load i1, ptr {tp}");
                    let _ = writeln!(s, "  br i1 {pok}, label %{pl_ok}, label %{pl_err}");
                    let _ = writeln!(s, "{pl_err}:");
                    let _ = writeln!(s, "  call void @cune_arr_free(ptr {row})");
                    let _ = writeln!(s, "  call void @cune_arr_free(ptr {rows})");
                    let em = self.emit_str_ptr(&format!("invalid float in CSV column '{}'", f.name));
                    self.emit_res_err(&mut s, &em, Some(&obj), Some(&p));
                    let _ = writeln!(s, "{pl_ok}:");
                    let _ = writeln!(s, "  store double {v}, ptr {fp}");
                }
                LTy::Bool => {
                    let ts = self.emit_str_ptr("true");
                    let v = self.reg();
                    let _ = writeln!(s, "  {v} = call i1 @cune_str_eq(ptr {cell}, ptr {ts})");
                    let _ = writeln!(s, "  store i1 {v}, ptr {fp}");
                }
                LTy::Str => {
                    if is_send {
                        let old = self.reg();
                        let dup = self.reg();
                        let _ = writeln!(s, "  {old} = load ptr, ptr {fp}");
                        let _ = writeln!(s, "  call void @cune_str_free_owned(ptr {old})");
                        let _ = writeln!(s, "  {dup} = call ptr @cune_str_dup_owned(ptr {cell})");
                        let _ = writeln!(s, "  store ptr {dup}, ptr {fp}");
                    } else {
                        let _ = writeln!(s, "  store ptr {cell}, ptr {fp}");
                    }
                }
                _ => {}
            }
            let _ = writeln!(s, "  br label %{cn_l}");
            let _ = writeln!(s, "{cn_l}:");
        }
        let otmp = self.reg();
        let _ = writeln!(s, "  {otmp} = alloca ptr");
        let _ = writeln!(s, "  store ptr {obj}, ptr {otmp}");
        let _ = writeln!(s, "  call void @cune_arr_push_raw(ptr {rows}, ptr {otmp})");
        let _ = writeln!(s, "  call void @cune_arr_free(ptr {row})");
        let _ = writeln!(s, "  br label %row_lp");

        let _ = writeln!(s, "ret_ok:");
        let _ = writeln!(s, "  call void @cune_parser_free(ptr {p})");
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {rows}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

    pub(super) fn emit_csv_write_helper(&mut self, c: &ClassDecl) {
        let cn = c.name.clone();
        let fields: Vec<FieldDecl> = c
            .header_fields
            .iter()
            .chain(c.body_fields.iter())
            .filter(|f| f.is_pub)
            .cloned()
            .collect();
        let comma = self.emit_str_ptr(",");
        let nl = self.emit_str_ptr("\n");

        let mut s = String::new();
        let _ = writeln!(s, "define %CuneRes_ptr @{cn}_csv_write(ptr %rows) {{");
        let _ = writeln!(s, "entry:");
        let sb = self.reg();
        let _ = writeln!(s, "  {sb} = call ptr @cune_sb_new()");
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {comma})");
            }
            let w = self.emit_str_ptr(f.alias.as_deref().unwrap_or(&f.name));
            let _ = writeln!(s, "  call void @cune_sb_push_csv_field(ptr {sb}, ptr {w})");
        }
        let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {nl})");
        let len = self.reg();
        let data = self.reg();
        let ip = self.reg();
        let _ = writeln!(s, "  {len} = call i64 @cune_arr_len(ptr %rows)");
        let _ = writeln!(s, "  {data} = call ptr @cune_arr_data(ptr %rows)");
        let _ = writeln!(s, "  {ip} = alloca i64");
        let _ = writeln!(s, "  store i64 0, ptr {ip}");
        let _ = writeln!(s, "  br label %lp");
        let _ = writeln!(s, "lp:");
        let iv = self.reg();
        let cmp = self.reg();
        let _ = writeln!(s, "  {iv} = load i64, ptr {ip}");
        let _ = writeln!(s, "  {cmp} = icmp slt i64 {iv}, {len}");
        let _ = writeln!(s, "  br i1 {cmp}, label %bd, label %end");
        let _ = writeln!(s, "bd:");
        let rp = self.reg();
        let obj = self.reg();
        let _ = writeln!(s, "  {rp} = getelementptr inbounds ptr, ptr {data}, i64 {iv}");
        let _ = writeln!(s, "  {obj} = load ptr, ptr {rp}");
        for (i, f) in fields.iter().enumerate() {
            if i > 0 {
                let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {comma})");
            }
            let (idx, ty) = self.class_field_idx[&cn][&f.name].clone();
            let fp = self.reg();
            let fv = self.reg();
            let _ = writeln!(s, "  {fp} = getelementptr inbounds %{cn}, ptr {obj}, i32 0, i32 {idx}");
            let _ = writeln!(s, "  {fv} = load {}, ptr {fp}", ty.ir_ty());
            match ty {
                LTy::Int => {
                    let t = self.reg();
                    let _ = writeln!(s, "  {t} = call ptr @cune_fmt_int(i64 {fv})");
                    let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {t})");
                }
                LTy::Float => {
                    let t = self.reg();
                    let _ = writeln!(s, "  {t} = call ptr @cune_fmt_float(double {fv})");
                    let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {t})");
                }
                LTy::Bool => {
                    let t = self.reg();
                    let _ = writeln!(s, "  {t} = call ptr @cune_fmt_bool(i1 zeroext {fv})");
                    let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {t})");
                }
                LTy::Str => {
                    let _ = writeln!(s, "  call void @cune_sb_push_csv_field(ptr {sb}, ptr {fv})");
                }
                _ => {}
            }
        }
        let _ = writeln!(s, "  call void @cune_sb_push(ptr {sb}, ptr {nl})");
        let nxt = self.reg();
        let _ = writeln!(s, "  {nxt} = add i64 {iv}, 1");
        let _ = writeln!(s, "  store i64 {nxt}, ptr {ip}");
        let _ = writeln!(s, "  br label %lp");
        let _ = writeln!(s, "end:");
        let out = self.reg();
        let r1 = self.reg();
        let r2 = self.reg();
        let _ = writeln!(s, "  {out} = call ptr @cune_sb_take(ptr {sb})");
        let _ = writeln!(s, "  {r1} = insertvalue %CuneRes_ptr zeroinitializer, i1 true, 0");
        let _ = writeln!(s, "  {r2} = insertvalue %CuneRes_ptr {r1}, ptr {out}, 1");
        let _ = writeln!(s, "  ret %CuneRes_ptr {r2}");
        let _ = writeln!(s, "}}\n");
        self.defs.push_str(&s);
    }

}
