//! One four-vertex strip per console rectangle, generated from dxil-spirv's vertex outputs.
//! The corner rule follows VIctory 8ff7913 (emit/rect.rs). The Vulkan stage follows
//! nativ64-gpu/src/shader/spirv/rect.rs.

use ash::vk;
use std::collections::{BTreeSet, HashMap};

pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_RECT_GS").is_none_or(|v| v != "0"))
}

// SPIR-V core opcodes and interface decorations.
const ENTRY_POINT: u16 = 15;
const TYPE_INT: u16 = 21;
const TYPE_FLOAT: u16 = 22;
const TYPE_VECTOR: u16 = 23;
const TYPE_ARRAY: u16 = 28;
const TYPE_POINTER: u16 = 32;
const CONSTANT: u16 = 43;
const VARIABLE: u16 = 59;
const LOAD: u16 = 61;
const STORE: u16 = 62;
const DECORATE: u16 = 71;
const EXTRACT: u16 = 81;
const FADD: u16 = 129;
const FSUB: u16 = 131;
const EMIT_VERTEX: u16 = 218;
const BUILT_IN: u32 = 11;
const LAYER: u32 = 9;
const VIEWPORT_INDEX: u32 = 10;
const FLAT: u32 = 14;
const SAMPLE: u32 = 17;
const LOCATION: u32 = 30;
const COMPONENT: u32 = 31;
const INPUT: u32 = 1;
const OUTPUT: u32 = 3;

#[derive(Debug, PartialEq, Eq)]
enum ValueType {
    Float(u32),
    Int(u32, u32),
    Vector(Box<Self>, u32),
    Array(Box<Self>, u32),
}

impl ValueType {
    fn from_spirv(
        id: u32,
        types: &HashMap<u32, (u16, &[u32])>,
        lengths: &HashMap<u32, u32>,
    ) -> Option<Self> {
        Some(match *types.get(&id)? {
            (TYPE_FLOAT, &[bits @ (16 | 32 | 64)]) => Self::Float(bits),
            (TYPE_INT, &[bits @ (16 | 32 | 64), signed]) => Self::Int(bits, signed),
            (TYPE_VECTOR, &[scalar, n]) => {
                Self::Vector(Box::new(Self::from_spirv(scalar, types, lengths)?), n)
            }
            (TYPE_ARRAY, &[element, len]) => Self::Array(
                Box::new(Self::from_spirv(element, types, lengths)?),
                *lengths.get(&len)?,
            ),
            _ => return None,
        })
    }

    fn scalar(&self) -> &Self {
        match self {
            Self::Vector(t, _) | Self::Array(t, _) => t.scalar(),
            t => t,
        }
    }

    fn locations(&self, component: u32) -> u32 {
        match self {
            Self::Array(t, n) => n * t.locations(component),
            _ => (component + self.components()).div_ceil(4),
        }
    }

    fn components(&self) -> u32 {
        match self {
            Self::Vector(t, n) | Self::Array(t, n) => n * t.components(),
            Self::Float(64) | Self::Int(64, _) => 2,
            _ => 1,
        }
    }
}

struct Varying<'a> {
    id: u32,
    ty: ValueType,
    decorations: Vec<&'a [u32]>,
}

impl Varying<'_> {
    fn builtin(&self) -> Option<u32> {
        self.decorations.iter().find_map(|d| match **d {
            [BUILT_IN, b] => Some(b),
            _ => None,
        })
    }

    fn location_end(&self) -> Option<u32> {
        let decoration = |kind| {
            self.decorations.iter().find_map(|d| match **d {
                [tag, value] if tag == kind => Some(value),
                _ => None,
            })
        };
        let location = decoration(LOCATION)?;
        let component = decoration(COMPONENT).unwrap_or(0);
        Some(location + self.ty.locations(component))
    }

    fn flat(&self) -> bool {
        matches!(self.ty.scalar(), ValueType::Int(..)) || self.decorations.contains(&&[FLAT][..])
    }
}

fn instructions(words: &[u32]) -> impl Iterator<Item = Result<(u16, &[u32]), String>> {
    let mut code = words.get(5..).unwrap_or_default();
    std::iter::from_fn(move || {
        let head = *code.first()?;
        let len = (head >> 16) as usize;
        if len == 0 || len > code.len() {
            code = &[];
            return Some(Err("invalid SPIR-V instruction".into()));
        }
        let (inst, rest) = code.split_at(len);
        code = rest;
        Some(Ok((head as u16, &inst[1..])))
    })
}

fn vertex_outputs<'a>(words: &'a [u32], entry: &str) -> Result<Vec<Varying<'a>>, String> {
    let mut types = HashMap::new();
    let mut lengths = HashMap::new();
    let mut outputs = HashMap::new();
    let mut decorations: HashMap<u32, Vec<&[u32]>> = HashMap::new();
    let mut interface = None;
    for inst in instructions(words) {
        let (op, operands) = inst?;
        match (op, operands) {
            (ENTRY_POINT, [0, _, rest @ ..]) => {
                let name: Vec<_> = rest
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .take_while(|b| *b != 0)
                    .collect();
                if name == entry.as_bytes() {
                    interface = rest.get(name.len() / 4 + 1..);
                }
            }
            (
                TYPE_FLOAT | TYPE_INT | TYPE_VECTOR | TYPE_ARRAY | TYPE_POINTER,
                [id, operands @ ..],
            ) => {
                types.insert(*id, (op, operands));
            }
            (CONSTANT, [_, id, literal]) => {
                lengths.insert(*id, *literal);
            }
            (VARIABLE, [ptr, id, OUTPUT, ..]) => {
                outputs.insert(*id, *ptr);
            }
            (DECORATE, [id, d @ ..]) => {
                decorations.entry(*id).or_default().push(d);
            }
            _ => {}
        }
    }
    let interface = interface.ok_or("entry point missing from rectangle vertex module")?;
    interface.iter().filter_map(|id| outputs.get(id).map(|ptr| (id, ptr))).map(|(id, ptr)| {
        let Some(&(TYPE_POINTER, &[OUTPUT, ty])) = types.get(ptr) else {
            return Err("invalid rectangle vertex output pointer".into());
        };
        let ty = ValueType::from_spirv(ty, &types, &lengths).ok_or("unsupported rectangle vertex output type")?;
        let varying = Varying { id: *id, ty, decorations: decorations.remove(id).unwrap_or_default() };
        match varying.builtin() {
            // Position, PointSize, ClipDistance and CullDistance are legal geometry inputs.
            Some(0 | 1 | 3 | 4 | LAYER | VIEWPORT_INDEX) => {}
            Some(b) => return Err(format!("rectangle vertex output BuiltIn {b} cannot be passed through the geometry stage")),
            None if varying.decorations.iter().any(|d| matches!(d, [LOCATION, _])) => {}
            None => return Err("rectangle vertex output has neither Location nor a supported BuiltIn".into()),
        }
        Ok(varying)
    }).collect()
}

fn emit(words: &mut Vec<u32>, op: u16, operands: &[u32]) {
    words.push(((operands.len() as u32 + 1) << 16) | u32::from(op));
    words.extend_from_slice(operands);
}

#[derive(Default)]
struct Module {
    bound: u32,
    capabilities: BTreeSet<u32>,
    interface: Vec<u32>,
    decorations: Vec<u32>,
    declarations: Vec<u32>,
    types: HashMap<(u16, Vec<u32>), u32>,
    constants: HashMap<u32, u32>,
    body: Vec<u32>,
}

impl Module {
    fn id(&mut self) -> u32 {
        self.bound += 1;
        self.bound
    }

    fn ty(&mut self, op: u16, args: &[u32]) -> u32 {
        let key = (op, args.to_vec());
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.id();
        let mut operands = vec![id];
        operands.extend_from_slice(args);
        emit(&mut self.declarations, op, &operands);
        self.types.insert(key, id);
        id
    }

    fn uint(&mut self, value: u32) -> u32 {
        if let Some(&id) = self.constants.get(&value) {
            return id;
        }
        let ty = self.ty(TYPE_INT, &[32, 0]);
        let id = self.id();
        emit(&mut self.declarations, CONSTANT, &[ty, id, value]);
        self.constants.insert(value, id);
        id
    }

    fn value_type(&mut self, ty: &ValueType) -> u32 {
        match ty {
            ValueType::Float(bits) => self.ty(TYPE_FLOAT, &[*bits]),
            ValueType::Int(bits, signed) => self.ty(TYPE_INT, &[*bits, *signed]),
            ValueType::Vector(t, n) => {
                let scalar = self.value_type(t);
                self.ty(TYPE_VECTOR, &[scalar, *n])
            }
            ValueType::Array(t, n) => {
                let element = self.value_type(t);
                let len = self.uint(*n);
                self.ty(TYPE_ARRAY, &[element, len])
            }
        }
    }

    fn variable(&mut self, storage: u32, ty: u32) -> u32 {
        let ptr = self.ty(TYPE_POINTER, &[storage, ty]);
        let var = self.id();
        emit(&mut self.declarations, VARIABLE, &[ptr, var, storage]);
        self.interface.push(var);
        var
    }

    fn decorate(&mut self, target: u32, args: &[u32]) {
        let mut operands = vec![target];
        operands.extend_from_slice(args);
        emit(&mut self.decorations, DECORATE, &operands);
    }

    fn op(&mut self, op: u16, ty: u32, args: &[u32]) -> u32 {
        let id = self.id();
        let mut operands = vec![ty, id];
        operands.extend_from_slice(args);
        emit(&mut self.body, op, &operands);
        id
    }

    fn load_corner(&mut self, ty: u32, input: u32, corner: u32) -> u32 {
        let ptr = self.ty(TYPE_POINTER, &[INPUT, ty]);
        let address = self.op(65, ptr, &[input, corner]); // OpAccessChain
        self.op(LOAD, ty, &[address])
    }

    fn complete(&mut self, ty: &ValueType, abc: [u32; 3]) -> u32 {
        let id = self.value_type(ty);
        if let ValueType::Array(element, n) = ty {
            let element_id = self.value_type(element);
            let values: Vec<_> = (0..*n)
                .map(|i| {
                    let parts = abc.map(|v| self.op(EXTRACT, element_id, &[v, i]));
                    self.complete(element, parts)
                })
                .collect();
            return self.op(80, id, &values); // OpCompositeConstruct
        }
        if matches!(ty.scalar(), ValueType::Float(16)) {
            let wide = match ty {
                ValueType::Vector(_, n) => ValueType::Vector(Box::new(ValueType::Float(32)), *n),
                _ => ValueType::Float(32),
            };
            let wide_id = self.value_type(&wide);
            let abc = abc.map(|v| self.op(115, wide_id, &[v])); // OpFConvert
            let value = self.complete(&wide, abc);
            return self.op(115, id, &[value]);
        }
        let [a, b, c] = abc;
        let sum = self.op(FADD, id, &[a, b]);
        self.op(FSUB, id, &[sum, c])
    }

    fn finish(self, main: u32) -> Vec<u32> {
        let mut words = vec![0x0723_0203, 0x0001_0300, 0, self.bound + 1, 0];
        for cap in self.capabilities {
            emit(&mut words, 17, &[cap]); // OpCapability
        }
        emit(&mut words, 14, &[0, 1]); // OpMemoryModel Logical GLSL450
        let mut entry = vec![3, main, u32::from_le_bytes(*b"main"), 0];
        entry.extend(self.interface);
        emit(&mut words, ENTRY_POINT, &entry);
        // Invocations, Triangles, OutputTriangleStrip, OutputVertices.
        for mode in [&[0, 1][..], &[22], &[29], &[26, 4]] {
            let mut operands = vec![main];
            operands.extend_from_slice(mode);
            emit(&mut words, 16, &operands); // OpExecutionMode
        }
        words.extend(self.decorations);
        words.extend(self.declarations);
        words.extend(self.body);
        words
    }
}

struct Attribute {
    ty: ValueType,
    ty_id: u32,
    input: u32,
    output: u32,
    flat: bool,
    per_primitive: bool,
}

pub(super) struct Shaders {
    pub(super) vertex: Option<Vec<u32>>,
    pub(super) geometry: Vec<u32>,
    pub(super) components: u32,
}

/// Generates the rectangle geometry stage, with a vertex-module variant for layer and viewport outputs.
pub(super) fn generate(
    vertex: &[u32],
    entry: &str,
    features: &vk::PhysicalDeviceFeatures,
    limits: &vk::PhysicalDeviceLimits,
) -> Result<Shaders, String> {
    let varyings = vertex_outputs(vertex, entry)?;
    let position = varyings
        .iter()
        .position(|v| v.builtin() == Some(0))
        .ok_or("rectangle vertex shader has no Position output")?;
    if varyings[position].ty != ValueType::Vector(Box::new(ValueType::Float(32)), 4) {
        return Err("rectangle vertex shader Position is not a float4".into());
    }

    let mut m = Module::default();
    m.capabilities.extend([1, 2]); // Shader, Geometry
    let [zero, one, two, three] = [0, 1, 2, 3].map(|x| m.uint(x));
    let mut attrs = Vec::new();
    let mut next_location = varyings
        .iter()
        .filter_map(Varying::location_end)
        .max()
        .unwrap_or(0);
    let mut remapped = HashMap::new();
    for varying in varyings {
        let per_primitive = matches!(varying.builtin(), Some(LAYER | VIEWPORT_INDEX));
        if per_primitive {
            // Vulkan only permits these BuiltIns as GS outputs. Carry them into the GS via
            // private locations shared by this pair of stages.
            let max_locations = limits
                .max_vertex_output_components
                .min(limits.max_geometry_input_components)
                / 4;
            if next_location >= max_locations {
                return Err("rectangle geometry stage has no spare varying location for Layer or ViewportIndex".into());
            }
            remapped.insert(varying.id, next_location);
            next_location += 1;
        }
        match varying.ty.scalar() {
            ValueType::Float(16) | ValueType::Int(16, _) => {
                // StorageInputOutput16
                m.capabilities.insert(4436);
            }
            ValueType::Float(64) => {
                m.capabilities.insert(10);
            } // Float64
            ValueType::Int(64, _) => {
                m.capabilities.insert(11);
            } // Int64
            _ => {}
        }
        match varying.builtin() {
            Some(1) => {
                if features.shader_tessellation_and_geometry_point_size == vk::FALSE {
                    return Err(
                        "rectangle geometry stage cannot pass PointSize on this device".into(),
                    );
                }
                m.capabilities.insert(24);
            } // GeometryPointSize
            Some(3) => {
                m.capabilities.insert(32);
            } // ClipDistance
            Some(4) => {
                m.capabilities.insert(33);
            } // CullDistance
            Some(VIEWPORT_INDEX) => {
                if features.multi_viewport == vk::FALSE {
                    return Err(
                        "rectangle geometry stage cannot pass ViewportIndex on this device".into(),
                    );
                }
                m.capabilities.insert(57); // MultiViewport
            }
            _ => {}
        }
        let ty_id = m.value_type(&varying.ty);
        let array = m.ty(TYPE_ARRAY, &[ty_id, three]);
        let input = m.variable(INPUT, array);
        let output = m.variable(OUTPUT, ty_id);
        for &d in &varying.decorations {
            match d {
                [BUILT_IN, LAYER | VIEWPORT_INDEX] => {
                    m.decorate(input, &[LOCATION, remapped[&varying.id]]);
                    m.decorate(output, d);
                }
                [LOCATION | COMPONENT | BUILT_IN, _] => {
                    m.decorate(input, d);
                    m.decorate(output, d);
                }
                [0 | 13 | FLAT | 16 | SAMPLE | 18] => {
                    m.decorate(output, d);
                    if d == [SAMPLE] {
                        m.capabilities.insert(35); // SampleRateShading
                    }
                }
                _ => {}
            }
        }
        let flat = varying.flat();
        attrs.push(Attribute {
            ty: varying.ty,
            ty_id,
            input,
            output,
            flat,
            per_primitive,
        });
    }

    // Both triangles belong to the same console primitive.
    let int = m.ty(TYPE_INT, &[32, 1]);
    let primitive_in = m.variable(INPUT, int);
    let primitive_out = m.variable(OUTPUT, int);
    for var in [primitive_in, primitive_out] {
        m.decorate(var, &[BUILT_IN, 7]); // PrimitiveId
    }

    let void = m.ty(19, &[]);
    let bool_ty = m.ty(20, &[]);
    let float = m.ty(TYPE_FLOAT, &[32]);
    let uint = m.ty(TYPE_INT, &[32, 0]);
    let function = m.ty(33, &[void]);
    let main = m.id();
    let label = m.id();
    emit(&mut m.body, 54, &[void, main, 0, function]); // OpFunction
    emit(&mut m.body, 248, &[label]); // OpLabel

    let pos = &attrs[position];
    let xy = [zero, one, two].map(|i| {
        let p = m.load_corner(pos.ty_id, pos.input, i);
        [0, 1].map(|component| m.op(EXTRACT, float, &[p, component]))
    });
    let side = |m: &mut Module, i: usize, j: usize| {
        let [dx, dy] = [0, 1].map(|k| m.op(FSUB, float, &[xy[i][k], xy[j][k]]));
        let xx = m.op(133, float, &[dx, dx]); // OpFMul
        let yy = m.op(133, float, &[dy, dy]);
        let squared = m.op(FADD, float, &[xx, yy]);
        for value in [dx, dy, xx, yy, squared] {
            m.decorate(value, &[42]); // NoContraction keeps the CPU rule's rounding.
        }
        squared
    };
    let [d12, d20, d01] = [(1, 2), (2, 0), (0, 1)].map(|(i, j)| side(&mut m, i, j));
    let longest = |m: &mut Module, d, x, y| {
        let gt_x = m.op(186, bool_ty, &[d, x]); // OpFOrdGreaterThan
        let gt_y = m.op(186, bool_ty, &[d, y]);
        m.op(167, bool_ty, &[gt_x, gt_y]) // OpLogicalAnd
    };
    let at0 = longest(&mut m, d12, d20, d01);
    let at2 = longest(&mut m, d01, d12, d20);
    let mut pick = |x0, x1, x2| {
        let fallback = m.op(169, uint, &[at2, x2, x1]); // OpSelect
        m.op(169, uint, &[at0, x0, fallback])
    };
    // The strip triangles are (c, b, a) and (a, b, v3). The first is a cyclic
    // rotation of the input triangle, so both keep its winding.
    let c = pick(zero, one, two);
    let b = pick(one, two, zero);
    let a = pick(two, zero, one);
    let primitive_id = m.op(LOAD, int, &[primitive_in]);
    let mut vertices = Vec::new();
    for attr in &attrs {
        let load = |m: &mut Module, corner| m.load_corner(attr.ty_id, attr.input, corner);
        let value = if attr.per_primitive {
            // Layer and viewport are constant for the primitive.
            [load(&mut m, zero); 4]
        } else if attr.flat {
            // The strip's first two vertices provoke its two triangles. Keep the
            // flat values of the original (v0, v1, v2) and completing (a, b, v3) lists.
            let first = load(&mut m, zero);
            let second = load(&mut m, a);
            [first, second, second, second]
        } else {
            let [a, b, c] = [a, b, c].map(|corner| load(&mut m, corner));
            [c, b, a, m.complete(&attr.ty, [a, b, c])]
        };
        vertices.push(value);
    }
    for i in 0..4 {
        for (attr, values) in attrs.iter().zip(&vertices) {
            emit(&mut m.body, STORE, &[attr.output, values[i]]);
        }
        emit(&mut m.body, STORE, &[primitive_out, primitive_id]);
        emit(&mut m.body, EMIT_VERTEX, &[]);
    }
    emit(&mut m.body, 219, &[]); // OpEndPrimitive
    emit(&mut m.body, 253, &[]); // OpReturn
    emit(&mut m.body, 56, &[]); // OpFunctionEnd

    let components = 1 + attrs.iter().map(|attr| attr.ty.components()).sum::<u32>();
    let vertex = if remapped.is_empty() {
        None
    } else {
        let mut rewritten = vertex[..5].to_vec();
        for inst in instructions(vertex) {
            let (op, args) = inst?;
            if let (DECORATE, [id, BUILT_IN, _]) = (op, args)
                && let Some(&location) = remapped.get(id)
            {
                emit(&mut rewritten, DECORATE, &[*id, LOCATION, location]);
            } else {
                emit(&mut rewritten, op, args);
            }
        }
        Some(rewritten)
    };
    Ok(Shaders {
        vertex,
        geometry: m.finish(main),
        components,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The standalone outputs, component packing, and clip-distance array used by dxil-spirv.
    fn vertex_interface(extra_outputs: bool) -> Vec<u32> {
        let mut m = Module::default();
        let float = m.ty(TYPE_FLOAT, &[32]);
        let vec2 = m.ty(TYPE_VECTOR, &[float, 2]);
        let vec4 = m.ty(TYPE_VECTOR, &[float, 4]);
        let int = m.ty(TYPE_INT, &[32, 0]);
        let len = m.uint(2);
        let clip = m.ty(TYPE_ARRAY, &[float, len]);
        for (ty, decoration) in [
            (vec4, &[BUILT_IN, 0][..]),
            (vec2, &[LOCATION, 1]),
            (int, &[LOCATION, 1]),
            (clip, &[BUILT_IN, 3]),
        ] {
            let var = m.variable(OUTPUT, ty);
            m.decorate(var, decoration);
            if ty == int {
                m.decorate(var, &[COMPONENT, 2]);
                m.decorate(var, &[FLAT]);
            }
        }
        if extra_outputs {
            let half = m.ty(TYPE_FLOAT, &[16]);
            let out = m.variable(OUTPUT, half);
            m.decorate(out, &[LOCATION, 4]);
            for b in [LAYER, VIEWPORT_INDEX] {
                let out = m.variable(OUTPUT, int);
                m.decorate(out, &[BUILT_IN, b]);
            }
        }
        let mut words = vec![0x0723_0203, 0x0001_0300, 0, m.bound + 2, 0];
        let mut entry = vec![0, m.bound + 1, u32::from_le_bytes(*b"main"), 0];
        entry.extend(m.interface);
        emit(&mut words, ENTRY_POINT, &entry);
        words.extend(m.decorations);
        words.extend(m.declarations);
        words
    }

    #[test]
    fn rect_geometry_module_validates() {
        let features = vk::PhysicalDeviceFeatures::default().multi_viewport(true);
        let limits = vk::PhysicalDeviceLimits {
            max_vertex_output_components: 64,
            max_geometry_input_components: 64,
            ..Default::default()
        };
        let shaders = generate(&vertex_interface(false), "main", &features, &limits).unwrap();
        assert!(shaders.vertex.is_none());
        assert_eq!(shaders.components, 10);
        let words = shaders.geometry;
        let ops: Vec<_> = instructions(&words).collect::<Result<_, _>>().unwrap();
        assert_eq!(ops.iter().filter(|(op, _)| *op == EMIT_VERTEX).count(), 4);
        assert!(
            ops.iter()
                .any(|(op, args)| *op == 16 && matches!(args, [_, 0, 1]))
        );
        assert!(
            ops.iter()
                .any(|(op, args)| *op == 16 && matches!(args, [_, 26, 4]))
        );
        assert_eq!(
            ops.iter()
                .filter(|(op, args)| *op == DECORATE && matches!(args, [_, COMPONENT, 2]))
                .count(),
            2
        );
        let (inputs, outputs) = crate::iface::locations(&words);
        assert!(inputs.contains_key(&1) && outputs.contains_key(&1));

        validate(&words);
    }

    #[test]
    fn vertex_layer_and_viewport_are_relayed_through_locations() {
        let features = vk::PhysicalDeviceFeatures::default().multi_viewport(true);
        let limits = vk::PhysicalDeviceLimits {
            max_vertex_output_components: 64,
            max_geometry_input_components: 64,
            ..Default::default()
        };
        let shaders = generate(&vertex_interface(true), "main", &features, &limits).unwrap();
        let vertex = shaders.vertex.unwrap();
        let (_, outputs) = crate::iface::locations(&vertex);
        assert_eq!(outputs.keys().copied().collect::<Vec<_>>(), [1, 4, 5, 6]);
        let (inputs, outputs) = crate::iface::locations(&shaders.geometry);
        assert_eq!(inputs.keys().copied().collect::<Vec<_>>(), [1, 4, 5, 6]);
        assert_eq!(outputs.keys().copied().collect::<Vec<_>>(), [1, 4]);
        validate(&shaders.geometry);
    }

    fn validate(words: &[u32]) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rect.spv");
        let bytes: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        std::fs::write(&path, bytes).unwrap();
        match std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3"])
            .arg(path)
            .output()
        {
            Ok(result) => assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => panic!("spirv-val: {e}"),
        }
    }

    /// CPU twin of the shader comparisons, selects and strip assembly.
    fn strip(points: [[f32; 2]; 3]) -> [usize; 3] {
        let distance = |i: usize, j: usize| {
            let [x, y] = [0, 1].map(|k| points[i][k] - points[j][k]);
            x * x + y * y
        };
        let (d12, d20, d01) = (distance(1, 2), distance(2, 0), distance(0, 1));
        let at0 = d12 > d20 && d12 > d01;
        let at2 = d01 > d12 && d01 > d20;
        let pick = |[v0, v1, v2]: [usize; 3]| {
            if at0 {
                v0
            } else if at2 {
                v2
            } else {
                v1
            }
        };
        [pick([0, 1, 2]), pick([1, 2, 0]), pick([2, 0, 1])]
    }

    #[test]
    fn rect_strip_matches_cpu_expansion() {
        use crate::primitive::{expand_rects, right_angle};
        let [p, q, r] = [[0.0, 0.0], [0.0, 1.0], [1.0, 0.0]];
        for (points, right) in [
            ([p, q, r], 0),
            ([q, p, r], 1),
            ([q, r, p], 2),
            ([r, q, p], 2),
            ([p, r, q], 0),
            ([r, p, q], 1),
            ([p, p, r], 1),
            ([p, [f32::NAN, 0.0], r], 1),
            ([p, r, [2.0, 0.0]], 1),
        ] {
            let [c, b, a] = strip(points);
            assert_eq!(c, right);
            assert_eq!(c, right_angle(points));
            assert_eq!([b, a], [(c + 1) % 3, (c + 2) % 3]);
            let src: Vec<_> = points
                .into_iter()
                .flatten()
                .flat_map(f32::to_le_bytes)
                .collect();
            let mut dst = [0; 32];
            expand_rects(&src, &mut dst, 8, &[(0, 16)]);
            let fourth = |k: usize| points[a][k] + points[b][k] - points[c][k];
            for (i, bytes) in dst[24..].as_chunks::<4>().0.iter().enumerate() {
                let computed = f32::from_le_bytes(*bytes);
                assert!(computed == fourth(i) || (computed.is_nan() && fourth(i).is_nan()));
            }
        }
    }
}
