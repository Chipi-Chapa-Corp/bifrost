use libc::{RTLD_NOW, c_char, c_void, dlopen, dlsym};
use std::ffi::CString;
use std::ptr;
use std::time::{Duration, Instant};

type VkResult = i32;
type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;
type VkDevice = *mut c_void;
type VkQueue = *mut c_void;
type VkCommandPool = u64;
type VkCommandBuffer = *mut c_void;
type VkFence = u64;

const VK_SUCCESS: VkResult = 0;
const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
const VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
const VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: u32 = 3;
const VK_STRUCTURE_TYPE_SUBMIT_INFO: u32 = 4;
const VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO: u32 = 39;
const VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
const VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
const VK_QUEUE_COMPUTE_BIT: u32 = 0x2;

#[repr(C)]
struct VkApplicationInfo {
    s_type: u32,
    p_next: *const c_void,
    p_application_name: *const c_char,
    application_version: u32,
    p_engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct VkInstanceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    p_application_info: *const VkApplicationInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkQueueFamilyProperties {
    queue_flags: u32,
    queue_count: u32,
    timestamp_valid_bits: u32,
    min_image_transfer_granularity: [u32; 3],
}

#[repr(C)]
struct VkDeviceQueueCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_family_index: u32,
    queue_count: u32,
    p_queue_priorities: *const f32,
}

#[repr(C)]
struct VkDeviceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_create_info_count: u32,
    p_queue_create_infos: *const VkDeviceQueueCreateInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
    p_enabled_features: *const c_void,
}

#[repr(C)]
struct VkCommandPoolCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    queue_family_index: u32,
}

#[repr(C)]
struct VkCommandBufferAllocateInfo {
    s_type: u32,
    p_next: *const c_void,
    command_pool: VkCommandPool,
    level: u32,
    command_buffer_count: u32,
}

#[repr(C)]
struct VkCommandBufferBeginInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    p_inheritance_info: *const c_void,
}

#[repr(C)]
struct VkSubmitInfo {
    s_type: u32,
    p_next: *const c_void,
    wait_semaphore_count: u32,
    p_wait_semaphores: *const u64,
    p_wait_dst_stage_mask: *const u32,
    command_buffer_count: u32,
    p_command_buffers: *const VkCommandBuffer,
    signal_semaphore_count: u32,
    p_signal_semaphores: *const u64,
}

#[repr(C)]
struct VkPhysicalDeviceProperties {
    api_version: u32,
    driver_version: u32,
    vendor_id: u32,
    device_id: u32,
    device_type: u32,
    device_name: [c_char; 256],
    pipeline_cache_uuid: [u8; 16],
    _rest: [u8; 1024],
}

type PfnGetInstanceProcAddr = unsafe extern "C" fn(VkInstance, *const c_char) -> *const c_void;
type PfnCreateInstance = unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult;
type PfnDestroyInstance = unsafe extern "C" fn(VkInstance, *const c_void);
type PfnEnumeratePhysicalDevices = unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult;
type PfnGetPhysicalDeviceProperties = unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties);
type PfnGetPhysicalDeviceQueueFamilyProperties = unsafe extern "C" fn(VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);
type PfnCreateDevice = unsafe extern "C" fn(VkPhysicalDevice, *const VkDeviceCreateInfo, *const c_void, *mut VkDevice) -> VkResult;
type PfnDestroyDevice = unsafe extern "C" fn(VkDevice, *const c_void);
type PfnGetDeviceProcAddr = unsafe extern "C" fn(VkDevice, *const c_char) -> *const c_void;
type PfnGetDeviceQueue = unsafe extern "C" fn(VkDevice, u32, u32, *mut VkQueue);
type PfnCreateCommandPool = unsafe extern "C" fn(VkDevice, *const VkCommandPoolCreateInfo, *const c_void, *mut VkCommandPool) -> VkResult;
type PfnDestroyCommandPool = unsafe extern "C" fn(VkDevice, VkCommandPool, *const c_void);
type PfnAllocateCommandBuffers = unsafe extern "C" fn(VkDevice, *const VkCommandBufferAllocateInfo, *mut VkCommandBuffer) -> VkResult;
type PfnBeginCommandBuffer = unsafe extern "C" fn(VkCommandBuffer, *const VkCommandBufferBeginInfo) -> VkResult;
type PfnEndCommandBuffer = unsafe extern "C" fn(VkCommandBuffer) -> VkResult;
type PfnQueueSubmit = unsafe extern "C" fn(VkQueue, u32, *const VkSubmitInfo, VkFence) -> VkResult;
type PfnQueueWaitIdle = unsafe extern "C" fn(VkQueue) -> VkResult;

unsafe fn load_inst<T>(gipa: PfnGetInstanceProcAddr, inst: VkInstance, name: &str) -> T {
    let cname = CString::new(name).unwrap();
    let ptr = unsafe { gipa(inst, cname.as_ptr()) };
    assert!(!ptr.is_null(), "missing Vulkan instance symbol {name}");
    unsafe { std::mem::transmute_copy(&ptr) }
}

unsafe fn load_dev<T>(gdpa: PfnGetDeviceProcAddr, dev: VkDevice, name: &str) -> T {
    let cname = CString::new(name).unwrap();
    let ptr = unsafe { gdpa(dev, cname.as_ptr()) };
    assert!(!ptr.is_null(), "missing Vulkan device symbol {name}");
    unsafe { std::mem::transmute_copy(&ptr) }
}

fn main() {
    let duration_sec: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);

    unsafe {
        let lib_name = CString::new("libvulkan.so.1").unwrap();
        let lib = dlopen(lib_name.as_ptr(), RTLD_NOW);
        assert!(!lib.is_null(), "failed to dlopen libvulkan.so.1");

        let sym = CString::new("vkGetInstanceProcAddr").unwrap();
        let gipa: PfnGetInstanceProcAddr = std::mem::transmute(dlsym(lib, sym.as_ptr()));
        let create_instance: PfnCreateInstance = load_inst(gipa, ptr::null_mut(), "vkCreateInstance");

        let app_name = CString::new("bifrost-vk-test").unwrap();
        let app_info = VkApplicationInfo {
            s_type: VK_STRUCTURE_TYPE_APPLICATION_INFO,
            p_next: ptr::null(),
            p_application_name: app_name.as_ptr(),
            application_version: 1,
            p_engine_name: app_name.as_ptr(),
            engine_version: 1,
            api_version: (1 << 22) | (3 << 12),
        };
        let inst_ci = VkInstanceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            p_application_info: &app_info,
            enabled_layer_count: 0,
            pp_enabled_layer_names: ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: ptr::null(),
        };
        let mut instance: VkInstance = ptr::null_mut();
        assert_eq!(create_instance(&inst_ci, ptr::null(), &mut instance), VK_SUCCESS);

        let enum_phys: PfnEnumeratePhysicalDevices = load_inst(gipa, instance, "vkEnumeratePhysicalDevices");
        let get_props: PfnGetPhysicalDeviceProperties = load_inst(gipa, instance, "vkGetPhysicalDeviceProperties");
        let get_qf: PfnGetPhysicalDeviceQueueFamilyProperties = load_inst(gipa, instance, "vkGetPhysicalDeviceQueueFamilyProperties");
        let create_device: PfnCreateDevice = load_inst(gipa, instance, "vkCreateDevice");
        let gdpa: PfnGetDeviceProcAddr = load_inst(gipa, instance, "vkGetDeviceProcAddr");
        let destroy_instance: PfnDestroyInstance = load_inst(gipa, instance, "vkDestroyInstance");

        let mut pcount = 0u32;
        assert_eq!(enum_phys(instance, &mut pcount, ptr::null_mut()), VK_SUCCESS);
        assert!(pcount > 0, "no Vulkan physical devices found");
        let mut phys_list = vec![ptr::null_mut(); pcount as usize];
        assert_eq!(enum_phys(instance, &mut pcount, phys_list.as_mut_ptr()), VK_SUCCESS);

        let mut chosen = phys_list[0];
        let mut chosen_name = String::new();
        for &p in &phys_list {
            let mut props: VkPhysicalDeviceProperties = std::mem::zeroed();
            get_props(p, &mut props);
            let name = std::ffi::CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy().to_string();
            if props.device_type == 2 {
                chosen = p;
                chosen_name = name;
                break;
            }
            if chosen_name.is_empty() {
                chosen_name = name;
            }
        }
        println!("GPU: {chosen_name}");

        let mut qf_count = 0u32;
        get_qf(chosen, &mut qf_count, ptr::null_mut());
        let mut qfs = vec![
            VkQueueFamilyProperties {
                queue_flags: 0,
                queue_count: 0,
                timestamp_valid_bits: 0,
                min_image_transfer_granularity: [0; 3],
            };
            qf_count as usize
        ];
        get_qf(chosen, &mut qf_count, qfs.as_mut_ptr());
        let qf_idx = qfs
            .iter()
            .position(|q| (q.queue_flags & VK_QUEUE_COMPUTE_BIT) != 0)
            .expect("no compute queue family") as u32;

        let prio = 0.5f32;
        let qci = VkDeviceQueueCreateInfo {
            s_type: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            queue_family_index: qf_idx,
            queue_count: 1,
            p_queue_priorities: &prio,
        };
        let dci = VkDeviceCreateInfo {
            s_type: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            queue_create_info_count: 1,
            p_queue_create_infos: &qci,
            enabled_layer_count: 0,
            pp_enabled_layer_names: ptr::null(),
            enabled_extension_count: 0,
            pp_enabled_extension_names: ptr::null(),
            p_enabled_features: ptr::null(),
        };
        let mut device: VkDevice = ptr::null_mut();
        assert_eq!(create_device(chosen, &dci, ptr::null(), &mut device), VK_SUCCESS);

        let get_queue: PfnGetDeviceQueue = load_dev(gdpa, device, "vkGetDeviceQueue");
        let create_pool: PfnCreateCommandPool = load_dev(gdpa, device, "vkCreateCommandPool");
        let destroy_pool: PfnDestroyCommandPool = load_dev(gdpa, device, "vkDestroyCommandPool");
        let alloc_cb: PfnAllocateCommandBuffers = load_dev(gdpa, device, "vkAllocateCommandBuffers");
        let begin_cb: PfnBeginCommandBuffer = load_dev(gdpa, device, "vkBeginCommandBuffer");
        let end_cb: PfnEndCommandBuffer = load_dev(gdpa, device, "vkEndCommandBuffer");
        let queue_submit: PfnQueueSubmit = load_dev(gdpa, device, "vkQueueSubmit");
        let queue_wait: PfnQueueWaitIdle = load_dev(gdpa, device, "vkQueueWaitIdle");
        let destroy_device: PfnDestroyDevice = load_dev(gdpa, device, "vkDestroyDevice");

        let mut queue: VkQueue = ptr::null_mut();
        get_queue(device, qf_idx, 0, &mut queue);

        let pool_ci = VkCommandPoolCreateInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            p_next: ptr::null(),
            flags: 0,
            queue_family_index: qf_idx,
        };
        let mut pool: VkCommandPool = 0;
        assert_eq!(create_pool(device, &pool_ci, ptr::null(), &mut pool), VK_SUCCESS);

        let alloc_info = VkCommandBufferAllocateInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            p_next: ptr::null(),
            command_pool: pool,
            level: 0,
            command_buffer_count: 1,
        };
        let mut cb: VkCommandBuffer = ptr::null_mut();
        assert_eq!(alloc_cb(device, &alloc_info, &mut cb), VK_SUCCESS);

        let begin_info = VkCommandBufferBeginInfo {
            s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            p_next: ptr::null(),
            flags: 0,
            p_inheritance_info: ptr::null(),
        };
        assert_eq!(begin_cb(cb, &begin_info), VK_SUCCESS);
        assert_eq!(end_cb(cb), VK_SUCCESS);

        let submit = VkSubmitInfo {
            s_type: VK_STRUCTURE_TYPE_SUBMIT_INFO,
            p_next: ptr::null(),
            wait_semaphore_count: 0,
            p_wait_semaphores: ptr::null(),
            p_wait_dst_stage_mask: ptr::null(),
            command_buffer_count: 1,
            p_command_buffers: &cb,
            signal_semaphore_count: 0,
            p_signal_semaphores: ptr::null(),
        };

        let start = Instant::now();
        let mut window_start = start;
        let mut window_submits = 0u64;
        let mut total_submits = 0u64;

        while start.elapsed() < Duration::from_secs(duration_sec) {
            assert_eq!(queue_submit(queue, 1, &submit, 0), VK_SUCCESS);
            assert_eq!(queue_wait(queue), VK_SUCCESS);
            window_submits += 1;
            total_submits += 1;
            if window_start.elapsed() >= Duration::from_millis(250) {
                let secs = window_start.elapsed().as_secs_f64();
                println!(
                    "t={:.2}s submits={} rate={:.1}/s",
                    start.elapsed().as_secs_f64(),
                    window_submits,
                    window_submits as f64 / secs
                );
                window_submits = 0;
                window_start = Instant::now();
            }
        }
        println!("DONE total_submits={total_submits}");

        destroy_pool(device, pool, ptr::null());
        destroy_device(device, ptr::null());
        destroy_instance(instance, ptr::null());
    }
}
