#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/futex.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#include <vulkan/vk_layer.h>
#include <vulkan/vulkan.h>

#include "bifrost_shm.h"

#define BIFROST_LAYER_NAME "VK_LAYER_BIFROST_preempt"
#define MAX_INSTANCES 32
#define MAX_DEVICES   64
#define MAX_QUEUES    256

typedef struct InstanceEntry {
    void *key;
    PFN_vkGetInstanceProcAddr next_gipa;
    PFN_vkDestroyInstance next_destroy;
    PFN_vkEnumerateDeviceExtensionProperties next_enum_dev_ext;
} InstanceEntry;

typedef struct DeviceEntry {
    void *key;
    VkDevice device;
    PFN_vkGetDeviceProcAddr next_gdpa;
    PFN_vkDestroyDevice next_destroy;
    PFN_vkGetDeviceQueue next_get_queue;
    PFN_vkGetDeviceQueue2 next_get_queue2;
    PFN_vkQueueSubmit next_queue_submit;
    PFN_vkQueueSubmit2 next_queue_submit2;
    PFN_vkQueueSubmit2 next_queue_submit2_khr;
    PFN_vkDeviceWaitIdle next_device_wait_idle;
} DeviceEntry;

typedef struct QueueEntry {
    void *key;
    DeviceEntry *device;
} QueueEntry;

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static InstanceEntry g_instances[MAX_INSTANCES];
static DeviceEntry g_devices[MAX_DEVICES];
static QueueEntry g_queues[MAX_QUEUES];

static const BifrostShm *g_shm = NULL;
static pthread_once_t g_shm_once = PTHREAD_ONCE_INIT;

static inline void *dispatch_key(const void *handle) {
    return *(void *const *)handle;
}

static bool try_map_shm_path(const char *path) {
    if (!path || path[0] == '\0') {
        return false;
    }
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return false;
    }
    struct stat st;
    if (fstat(fd, &st) != 0 || (size_t)st.st_size < BIFROST_SHM_SIZE) {
        close(fd);
        return false;
    }
    void *ptr = mmap(NULL, BIFROST_SHM_SIZE, PROT_READ, MAP_SHARED, fd, 0);
    close(fd);
    if (ptr == MAP_FAILED) {
        return false;
    }
    const BifrostShm *shm = (const BifrostShm *)ptr;
    if (shm->magic != BIFROST_SHM_MAGIC || shm->version != BIFROST_SHM_VERSION) {
        munmap(ptr, BIFROST_SHM_SIZE);
        return false;
    }
    g_shm = shm;
    return true;
}

static void init_shm_once(void) {
    const char *env_path = getenv("BIFROST_SHM");
    if (try_map_shm_path(env_path)) {
        return;
    }
    if (try_map_shm_path("/run/bifrost/shm/control.shm")) {
        return;
    }
    if (try_map_shm_path("/run/bifrost/control.shm")) {
        return;
    }
    const char *xdg = getenv("XDG_RUNTIME_DIR");
    if (xdg && xdg[0] != '\0') {
        char buf[512];
        int n = snprintf(buf, sizeof(buf), "%s/bifrost/shm/control.shm", xdg);
        if (n > 0 && (size_t)n < sizeof(buf)) {
            if (try_map_shm_path(buf)) {
                return;
            }
        }
    }
    char fallback[128];
    int n = snprintf(fallback, sizeof(fallback), "/run/user/%u/bifrost/shm/control.shm", (unsigned)getuid());
    if (n > 0 && (size_t)n < sizeof(fallback)) {
        try_map_shm_path(fallback);
    }
}

static inline const BifrostShm *get_shm(void) {
    pthread_once(&g_shm_once, init_shm_once);
    return g_shm;
}

static inline uint32_t atomic_load_u32(const uint32_t *ptr) {
    return __atomic_load_n(ptr, __ATOMIC_ACQUIRE);
}

static void sleep_us(uint32_t us) {
    struct timespec req;
    req.tv_sec = (time_t)(us / 1000000u);
    req.tv_nsec = (long)((us % 1000000u) * 1000u);
    while (clock_nanosleep(CLOCK_MONOTONIC, 0, &req, &req) == EINTR) {
    }
}

static void gate_submit(DeviceEntry *dev) {
    const BifrostShm *shm = get_shm();
    if (!shm) {
        return;
    }

    uint32_t mode = atomic_load_u32(&shm->mode);
    if (__builtin_expect(mode == BIFROST_MODE_RUN, 1)) {
        return;
    }

    if (mode == BIFROST_MODE_THROTTLE) {
        uint32_t delay = atomic_load_u32(&shm->throttle_delay_us);
        if (delay < 100u) {
            delay = 100u;
        } else if (delay > 500000u) {
            delay = 500000u;
        }
        sleep_us(delay);
        return;
    }

    if (mode == BIFROST_MODE_PAUSE) {
        if (dev && dev->next_device_wait_idle) {
            dev->next_device_wait_idle(dev->device);
        }
        struct timespec timeout;
        timeout.tv_sec = 0;
        timeout.tv_nsec = 100000000L;
        while (atomic_load_u32(&shm->mode) == BIFROST_MODE_PAUSE) {
            syscall(SYS_futex, (uint32_t *)&shm->mode, FUTEX_WAIT, BIFROST_MODE_PAUSE, &timeout, NULL, 0);
        }
    }
}

static InstanceEntry *find_instance(void *key) {
    for (size_t i = 0; i < MAX_INSTANCES; i++) {
        if (g_instances[i].key == key) {
            return &g_instances[i];
        }
    }
    return NULL;
}

static InstanceEntry *alloc_instance(void *key) {
    for (size_t i = 0; i < MAX_INSTANCES; i++) {
        if (g_instances[i].key == NULL || g_instances[i].key == key) {
            g_instances[i].key = key;
            return &g_instances[i];
        }
    }
    return NULL;
}

static DeviceEntry *find_device(void *key) {
    for (size_t i = 0; i < MAX_DEVICES; i++) {
        if (g_devices[i].key == key) {
            return &g_devices[i];
        }
    }
    return NULL;
}

static DeviceEntry *alloc_device(void *key) {
    for (size_t i = 0; i < MAX_DEVICES; i++) {
        if (g_devices[i].key == NULL || g_devices[i].key == key) {
            g_devices[i].key = key;
            return &g_devices[i];
        }
    }
    return NULL;
}

static DeviceEntry *find_device_by_queue(VkQueue queue) {
    void *key = dispatch_key(queue);
    pthread_mutex_lock(&g_lock);
    DeviceEntry *found = NULL;
    for (size_t i = 0; i < MAX_QUEUES; i++) {
        if (g_queues[i].key == key) {
            found = g_queues[i].device;
            break;
        }
    }
    if (!found) {
        found = find_device(key);
    }
    pthread_mutex_unlock(&g_lock);
    return found;
}

static void register_queue(VkQueue queue, DeviceEntry *dev) {
    if (!queue || !dev) {
        return;
    }
    void *key = dispatch_key(queue);
    pthread_mutex_lock(&g_lock);
    for (size_t i = 0; i < MAX_QUEUES; i++) {
        if (g_queues[i].key == key || g_queues[i].key == NULL) {
            g_queues[i].key = key;
            g_queues[i].device = dev;
            break;
        }
    }
    pthread_mutex_unlock(&g_lock);
}

static VkLayerInstanceCreateInfo *find_instance_chain_info(const VkInstanceCreateInfo *pCreateInfo) {
    VkLayerInstanceCreateInfo *info = (VkLayerInstanceCreateInfo *)pCreateInfo->pNext;
    while (info && !(info->sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO &&
                     info->function == VK_LAYER_LINK_INFO)) {
        info = (VkLayerInstanceCreateInfo *)info->pNext;
    }
    return info;
}

static VkLayerDeviceCreateInfo *find_device_chain_info(const VkDeviceCreateInfo *pCreateInfo) {
    VkLayerDeviceCreateInfo *info = (VkLayerDeviceCreateInfo *)pCreateInfo->pNext;
    while (info && !(info->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO &&
                     info->function == VK_LAYER_LINK_INFO)) {
        info = (VkLayerDeviceCreateInfo *)info->pNext;
    }
    return info;
}

static bool has_queue_global_priority(const void *pNext) {
    const VkBaseInStructure *cur = (const VkBaseInStructure *)pNext;
    while (cur) {
        if (cur->sType == VK_STRUCTURE_TYPE_DEVICE_QUEUE_GLOBAL_PRIORITY_CREATE_INFO_EXT) {
            return true;
        }
        cur = cur->pNext;
    }
    return false;
}

static bool physical_device_supports_ext(InstanceEntry *inst, VkPhysicalDevice phys, const char *ext_name) {
    if (!inst || !inst->next_enum_dev_ext) {
        return false;
    }
    uint32_t count = 0;
    if (inst->next_enum_dev_ext(phys, NULL, &count, NULL) != VK_SUCCESS || count == 0) {
        return false;
    }
    VkExtensionProperties *props = (VkExtensionProperties *)calloc(count, sizeof(VkExtensionProperties));
    if (!props) {
        return false;
    }
    bool supported = false;
    if (inst->next_enum_dev_ext(phys, NULL, &count, props) == VK_SUCCESS) {
        for (uint32_t i = 0; i < count; i++) {
            if (strcmp(props[i].extensionName, ext_name) == 0) {
                supported = true;
                break;
            }
        }
    }
    free(props);
    return supported;
}

static VKAPI_ATTR VkResult VKAPI_CALL bifrost_CreateInstance(
    const VkInstanceCreateInfo *pCreateInfo,
    const VkAllocationCallbacks *pAllocator,
    VkInstance *pInstance
) {
    VkLayerInstanceCreateInfo *chain = find_instance_chain_info(pCreateInfo);
    if (!chain || !chain->u.pLayerInfo) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }

    PFN_vkGetInstanceProcAddr next_gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;

    PFN_vkCreateInstance next_create = (PFN_vkCreateInstance)next_gipa(NULL, "vkCreateInstance");
    if (!next_create) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }

    VkResult res = next_create(pCreateInfo, pAllocator, pInstance);
    if (res != VK_SUCCESS) {
        return res;
    }

    get_shm();

    pthread_mutex_lock(&g_lock);
    InstanceEntry *entry = alloc_instance(dispatch_key(*pInstance));
    if (entry) {
        entry->next_gipa = next_gipa;
        entry->next_destroy = (PFN_vkDestroyInstance)next_gipa(*pInstance, "vkDestroyInstance");
        entry->next_enum_dev_ext = (PFN_vkEnumerateDeviceExtensionProperties)
            next_gipa(*pInstance, "vkEnumerateDeviceExtensionProperties");
    }
    pthread_mutex_unlock(&g_lock);

    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL bifrost_DestroyInstance(
    VkInstance instance,
    const VkAllocationCallbacks *pAllocator
) {
    if (!instance) {
        return;
    }
    void *key = dispatch_key(instance);
    PFN_vkDestroyInstance next_destroy = NULL;
    pthread_mutex_lock(&g_lock);
    InstanceEntry *entry = find_instance(key);
    if (entry) {
        next_destroy = entry->next_destroy;
        memset(entry, 0, sizeof(*entry));
    }
    pthread_mutex_unlock(&g_lock);
    if (next_destroy) {
        next_destroy(instance, pAllocator);
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL bifrost_CreateDevice(
    VkPhysicalDevice physicalDevice,
    const VkDeviceCreateInfo *pCreateInfo,
    const VkAllocationCallbacks *pAllocator,
    VkDevice *pDevice
) {
    VkLayerDeviceCreateInfo *chain = find_device_chain_info(pCreateInfo);
    if (!chain || !chain->u.pLayerInfo) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }

    PFN_vkGetInstanceProcAddr next_gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    PFN_vkGetDeviceProcAddr next_gdpa = chain->u.pLayerInfo->pfnNextGetDeviceProcAddr;
    VkLayerDeviceLink *saved_link = chain->u.pLayerInfo;
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;

    PFN_vkCreateDevice next_create = (PFN_vkCreateDevice)next_gipa(NULL, "vkCreateDevice");
    if (!next_create) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }

    const BifrostShm *shm = get_shm();
    bool want_low_prio = true;
    if (shm) {
        want_low_prio = (atomic_load_u32(&shm->flags) & BIFROST_FLAG_LOW_PRIORITY) != 0;
    }
    const char *no_low = getenv("BIFROST_NO_LOW_PRIORITY");
    if (no_low && strcmp(no_low, "1") == 0) {
        want_low_prio = false;
    }

    pthread_mutex_lock(&g_lock);
    InstanceEntry *inst = find_instance(dispatch_key(physicalDevice));
    pthread_mutex_unlock(&g_lock);

    const char *prio_ext = NULL;
    if (want_low_prio && pCreateInfo->queueCreateInfoCount > 0) {
        if (physical_device_supports_ext(inst, physicalDevice, VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME)) {
            prio_ext = VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME;
        } else if (physical_device_supports_ext(inst, physicalDevice, VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME)) {
            prio_ext = VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME;
        }
    }

    VkResult res = VK_ERROR_INITIALIZATION_FAILED;
    if (prio_ext) {
        uint32_t qcount = pCreateInfo->queueCreateInfoCount;
        VkDeviceQueueCreateInfo *qinfos = (VkDeviceQueueCreateInfo *)calloc(qcount, sizeof(VkDeviceQueueCreateInfo));
        VkDeviceQueueGlobalPriorityCreateInfoEXT *qprios =
            (VkDeviceQueueGlobalPriorityCreateInfoEXT *)calloc(qcount, sizeof(VkDeviceQueueGlobalPriorityCreateInfoEXT));

        bool has_ext = false;
        for (uint32_t i = 0; i < pCreateInfo->enabledExtensionCount; i++) {
            if (strcmp(pCreateInfo->ppEnabledExtensionNames[i], prio_ext) == 0 ||
                strcmp(pCreateInfo->ppEnabledExtensionNames[i], VK_EXT_GLOBAL_PRIORITY_EXTENSION_NAME) == 0 ||
                strcmp(pCreateInfo->ppEnabledExtensionNames[i], VK_KHR_GLOBAL_PRIORITY_EXTENSION_NAME) == 0) {
                has_ext = true;
                break;
            }
        }

        uint32_t ext_count = pCreateInfo->enabledExtensionCount + (has_ext ? 0u : 1u);
        const char **exts = (const char **)calloc(ext_count ? ext_count : 1u, sizeof(const char *));

        if (qinfos && qprios && exts) {
            for (uint32_t i = 0; i < pCreateInfo->enabledExtensionCount; i++) {
                exts[i] = pCreateInfo->ppEnabledExtensionNames[i];
            }
            if (!has_ext) {
                exts[pCreateInfo->enabledExtensionCount] = prio_ext;
            }
            for (uint32_t i = 0; i < qcount; i++) {
                qinfos[i] = pCreateInfo->pQueueCreateInfos[i];
                if (!has_queue_global_priority(qinfos[i].pNext)) {
                    qprios[i].sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_GLOBAL_PRIORITY_CREATE_INFO_EXT;
                    qprios[i].pNext = qinfos[i].pNext;
                    qprios[i].globalPriority = VK_QUEUE_GLOBAL_PRIORITY_LOW_EXT;
                    qinfos[i].pNext = &qprios[i];
                }
            }

            VkDeviceCreateInfo mod = *pCreateInfo;
            mod.pQueueCreateInfos = qinfos;
            mod.enabledExtensionCount = ext_count;
            mod.ppEnabledExtensionNames = exts;

            res = next_create(physicalDevice, &mod, pAllocator, pDevice);
            if (res != VK_SUCCESS) {
                chain->u.pLayerInfo = saved_link->pNext;
                res = next_create(physicalDevice, pCreateInfo, pAllocator, pDevice);
            }
        } else {
            res = next_create(physicalDevice, pCreateInfo, pAllocator, pDevice);
        }

        free(exts);
        free(qprios);
        free(qinfos);
    } else {
        res = next_create(physicalDevice, pCreateInfo, pAllocator, pDevice);
    }

    if (res != VK_SUCCESS) {
        return res;
    }

    pthread_mutex_lock(&g_lock);
    DeviceEntry *dev = alloc_device(dispatch_key(*pDevice));
    if (dev) {
        dev->device = *pDevice;
        dev->next_gdpa = next_gdpa;
        dev->next_destroy = (PFN_vkDestroyDevice)next_gdpa(*pDevice, "vkDestroyDevice");
        dev->next_get_queue = (PFN_vkGetDeviceQueue)next_gdpa(*pDevice, "vkGetDeviceQueue");
        dev->next_get_queue2 = (PFN_vkGetDeviceQueue2)next_gdpa(*pDevice, "vkGetDeviceQueue2");
        dev->next_queue_submit = (PFN_vkQueueSubmit)next_gdpa(*pDevice, "vkQueueSubmit");
        dev->next_queue_submit2 = (PFN_vkQueueSubmit2)next_gdpa(*pDevice, "vkQueueSubmit2");
        dev->next_queue_submit2_khr = (PFN_vkQueueSubmit2)next_gdpa(*pDevice, "vkQueueSubmit2KHR");
        dev->next_device_wait_idle = (PFN_vkDeviceWaitIdle)next_gdpa(*pDevice, "vkDeviceWaitIdle");
    }
    pthread_mutex_unlock(&g_lock);

    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL bifrost_DestroyDevice(
    VkDevice device,
    const VkAllocationCallbacks *pAllocator
) {
    if (!device) {
        return;
    }
    void *key = dispatch_key(device);
    PFN_vkDestroyDevice next_destroy = NULL;
    pthread_mutex_lock(&g_lock);
    DeviceEntry *dev = find_device(key);
    if (dev) {
        next_destroy = dev->next_destroy;
        for (size_t i = 0; i < MAX_QUEUES; i++) {
            if (g_queues[i].device == dev) {
                g_queues[i].key = NULL;
                g_queues[i].device = NULL;
            }
        }
        memset(dev, 0, sizeof(*dev));
    }
    pthread_mutex_unlock(&g_lock);
    if (next_destroy) {
        next_destroy(device, pAllocator);
    }
}

static VKAPI_ATTR void VKAPI_CALL bifrost_GetDeviceQueue(
    VkDevice device,
    uint32_t queueFamilyIndex,
    uint32_t queueIndex,
    VkQueue *pQueue
) {
    pthread_mutex_lock(&g_lock);
    DeviceEntry *dev = find_device(dispatch_key(device));
    PFN_vkGetDeviceQueue next_fn = dev ? dev->next_get_queue : NULL;
    pthread_mutex_unlock(&g_lock);
    if (next_fn) {
        next_fn(device, queueFamilyIndex, queueIndex, pQueue);
        if (pQueue && *pQueue) {
            register_queue(*pQueue, dev);
        }
    }
}

static VKAPI_ATTR void VKAPI_CALL bifrost_GetDeviceQueue2(
    VkDevice device,
    const VkDeviceQueueInfo2 *pQueueInfo,
    VkQueue *pQueue
) {
    pthread_mutex_lock(&g_lock);
    DeviceEntry *dev = find_device(dispatch_key(device));
    PFN_vkGetDeviceQueue2 next_fn = dev ? dev->next_get_queue2 : NULL;
    pthread_mutex_unlock(&g_lock);
    if (next_fn) {
        next_fn(device, pQueueInfo, pQueue);
        if (pQueue && *pQueue) {
            register_queue(*pQueue, dev);
        }
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL bifrost_QueueSubmit(
    VkQueue queue,
    uint32_t submitCount,
    const VkSubmitInfo *pSubmits,
    VkFence fence
) {
    DeviceEntry *dev = find_device_by_queue(queue);
    gate_submit(dev);
    if (!dev || !dev->next_queue_submit) {
        return VK_ERROR_DEVICE_LOST;
    }
    return dev->next_queue_submit(queue, submitCount, pSubmits, fence);
}

static VKAPI_ATTR VkResult VKAPI_CALL bifrost_QueueSubmit2(
    VkQueue queue,
    uint32_t submitCount,
    const VkSubmitInfo2 *pSubmits,
    VkFence fence
) {
    DeviceEntry *dev = find_device_by_queue(queue);
    gate_submit(dev);
    if (!dev || !dev->next_queue_submit2) {
        return VK_ERROR_DEVICE_LOST;
    }
    return dev->next_queue_submit2(queue, submitCount, pSubmits, fence);
}

static VKAPI_ATTR VkResult VKAPI_CALL bifrost_QueueSubmit2KHR(
    VkQueue queue,
    uint32_t submitCount,
    const VkSubmitInfo2 *pSubmits,
    VkFence fence
) {
    DeviceEntry *dev = find_device_by_queue(queue);
    gate_submit(dev);
    if (!dev || !dev->next_queue_submit2_khr) {
        return VK_ERROR_DEVICE_LOST;
    }
    return dev->next_queue_submit2_khr(queue, submitCount, pSubmits, fence);
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL bifrost_GetDeviceProcAddr(VkDevice device, const char *pName) {
    if (!pName) {
        return NULL;
    }
    if (strcmp(pName, "vkGetDeviceProcAddr") == 0) return (PFN_vkVoidFunction)bifrost_GetDeviceProcAddr;
    if (strcmp(pName, "vkDestroyDevice") == 0) return (PFN_vkVoidFunction)bifrost_DestroyDevice;
    if (strcmp(pName, "vkGetDeviceQueue") == 0) return (PFN_vkVoidFunction)bifrost_GetDeviceQueue;
    if (strcmp(pName, "vkGetDeviceQueue2") == 0) return (PFN_vkVoidFunction)bifrost_GetDeviceQueue2;
    if (strcmp(pName, "vkQueueSubmit") == 0) return (PFN_vkVoidFunction)bifrost_QueueSubmit;
    if (strcmp(pName, "vkQueueSubmit2") == 0) return (PFN_vkVoidFunction)bifrost_QueueSubmit2;
    if (strcmp(pName, "vkQueueSubmit2KHR") == 0) return (PFN_vkVoidFunction)bifrost_QueueSubmit2KHR;

    if (!device) {
        return NULL;
    }
    pthread_mutex_lock(&g_lock);
    DeviceEntry *dev = find_device(dispatch_key(device));
    PFN_vkGetDeviceProcAddr next_gdpa = dev ? dev->next_gdpa : NULL;
    pthread_mutex_unlock(&g_lock);
    return next_gdpa ? next_gdpa(device, pName) : NULL;
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL bifrost_GetInstanceProcAddr(VkInstance instance, const char *pName) {
    if (!pName) {
        return NULL;
    }
    if (strcmp(pName, "vkGetInstanceProcAddr") == 0) return (PFN_vkVoidFunction)bifrost_GetInstanceProcAddr;
    if (strcmp(pName, "vkCreateInstance") == 0) return (PFN_vkVoidFunction)bifrost_CreateInstance;
    if (strcmp(pName, "vkDestroyInstance") == 0) return (PFN_vkVoidFunction)bifrost_DestroyInstance;
    if (strcmp(pName, "vkCreateDevice") == 0) return (PFN_vkVoidFunction)bifrost_CreateDevice;
    if (strcmp(pName, "vkGetDeviceProcAddr") == 0) return (PFN_vkVoidFunction)bifrost_GetDeviceProcAddr;

    if (!instance) {
        return NULL;
    }
    pthread_mutex_lock(&g_lock);
    InstanceEntry *inst = find_instance(dispatch_key(instance));
    PFN_vkGetInstanceProcAddr next_gipa = inst ? inst->next_gipa : NULL;
    pthread_mutex_unlock(&g_lock);
    return next_gipa ? next_gipa(instance, pName) : NULL;
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance instance, const char *pName) {
    return bifrost_GetInstanceProcAddr(instance, pName);
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice device, const char *pName) {
    return bifrost_GetDeviceProcAddr(device, pName);
}

VKAPI_ATTR VkResult VKAPI_CALL vkNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *pVersionStruct) {
    if (!pVersionStruct || pVersionStruct->sType != LAYER_NEGOTIATE_INTERFACE_STRUCT) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    if (pVersionStruct->loaderLayerInterfaceVersion >= 2) {
        pVersionStruct->loaderLayerInterfaceVersion = 2;
        pVersionStruct->pfnGetInstanceProcAddr = bifrost_GetInstanceProcAddr;
        pVersionStruct->pfnGetDeviceProcAddr = bifrost_GetDeviceProcAddr;
        pVersionStruct->pfnGetPhysicalDeviceProcAddr = NULL;
    }
    return VK_SUCCESS;
}
