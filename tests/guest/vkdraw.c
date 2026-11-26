/*
 * A small Vulkan program for the browser tests: it draws with the device whose name contains <device> and writes what
 * it drew (RGBA, 8 bits each, row after row) to <out>, or compares two such files. The tests run it with the virtio
 * GPU's device and with lavapipe (the guest's CPU Vulkan) and compare the pictures.
 *
 *   vkdraw copies <device> <out>   clears (a render pass's and an image's), copies (buffer to image, image to buffer
 *                                  with a row length, buffer fills and updates): no shader
 *   vkdraw cube <device> <out>     a textured, lit cube with depth (what vkcube draws): a uniform buffer read by
 *                                  gl_VertexIndex, a combined image sampler, derivatives
 *   vkdraw linear <device> <out>   the cube drawn into a linear image (by its DRM format modifier) in memory that
 *                                  can be exported as a dma-buf, as a swapchain's image is, and read from that memory
 *   vkdraw window <device>         what reading and writing mapped host visible memory costs, a 32-bit word at a
 *                                  time (with Venus, memory the guest maps through the device's host visible region)
 *   vkdraw upload <device>         a large upload, as a program loading its data does: 256 MiB copied into mapped host
 *                                  visible memory, to a device-local buffer, back, and checked; each step timed
 *   vkdraw compare <a> <b>         prints "differ <n> of <total> max <d> drawn <m>": pixels whose channels differ by
 *                                  more than 8, the largest difference, pixels of <a> not the background
 *
 * Built in the guest: cc -O1 -o vkdraw vkdraw.c -lvulkan -lm
 *
 * The shaders, as SPIR-V (glslangValidator -V --vn cube_vert cube.vert; and cube.frag):
 *
 * cube.vert:
 *
 * #version 450
 * layout(std140, binding = 0) uniform Scene {
 *     mat4 mvp;
 *     vec4 position[36];
 *     vec4 attr[36];
 * } scene;
 * layout(location = 0) out vec4 texcoord;
 * layout(location = 1) out vec3 frag_pos;
 * void main() {
 *     texcoord = scene.attr[gl_VertexIndex];
 *     gl_Position = scene.mvp * scene.position[gl_VertexIndex];
 *     frag_pos = gl_Position.xyz;
 * }
 *
 * cube.frag:
 *
 * #version 450
 * layout(binding = 1) uniform sampler2D tex;
 * layout(location = 0) in vec4 texcoord;
 * layout(location = 1) in vec3 frag_pos;
 * layout(location = 0) out vec4 color;
 * const vec3 light = normalize(vec3(-0.2, 0.2, 1.0));
 * void main() {
 *     vec3 n = normalize(cross(dFdx(frag_pos), dFdy(frag_pos)));
 *     float lit = max(0.25, abs(dot(light, n)));
 *     color = vec4(lit * texture(tex, texcoord.xy).rgb, 1.0);
 * }
 */
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <vulkan/vulkan.h>

static const uint32_t cube_vert[] = {
0x07230203,0x00010000,0x0008000b,0x0000002f,0x00000000,0x00020011,0x00000001,0x0006000b,
	0x00000001,0x4c534c47,0x6474732e,0x3035342e,0x00000000,0x0003000e,0x00000000,0x00000001,
	0x0009000f,0x00000000,0x00000004,0x6e69616d,0x00000000,0x00000009,0x00000015,0x0000001e,
	0x0000002b,0x00030003,0x00000002,0x000001c2,0x00040005,0x00000004,0x6e69616d,0x00000000,
	0x00050005,0x00000009,0x63786574,0x64726f6f,0x00000000,0x00040005,0x0000000f,0x6e656353,
	0x00000065,0x00040006,0x0000000f,0x00000000,0x0070766d,0x00060006,0x0000000f,0x00000001,
	0x69736f70,0x6e6f6974,0x00000000,0x00050006,0x0000000f,0x00000002,0x72747461,0x00000000,
	0x00040005,0x00000011,0x6e656373,0x00000065,0x00060005,0x00000015,0x565f6c67,0x65747265,
	0x646e4978,0x00007865,0x00060005,0x0000001c,0x505f6c67,0x65567265,0x78657472,0x00000000,
	0x00060006,0x0000001c,0x00000000,0x505f6c67,0x7469736f,0x006e6f69,0x00070006,0x0000001c,
	0x00000001,0x505f6c67,0x746e696f,0x657a6953,0x00000000,0x00070006,0x0000001c,0x00000002,
	0x435f6c67,0x4470696c,0x61747369,0x0065636e,0x00070006,0x0000001c,0x00000003,0x435f6c67,
	0x446c6c75,0x61747369,0x0065636e,0x00030005,0x0000001e,0x00000000,0x00050005,0x0000002b,
	0x67617266,0x736f705f,0x00000000,0x00040047,0x00000009,0x0000001e,0x00000000,0x00040047,
	0x0000000d,0x00000006,0x00000010,0x00040047,0x0000000e,0x00000006,0x00000010,0x00030047,
	0x0000000f,0x00000002,0x00040048,0x0000000f,0x00000000,0x00000005,0x00050048,0x0000000f,
	0x00000000,0x00000007,0x00000010,0x00050048,0x0000000f,0x00000000,0x00000023,0x00000000,
	0x00050048,0x0000000f,0x00000001,0x00000023,0x00000040,0x00050048,0x0000000f,0x00000002,
	0x00000023,0x00000280,0x00040047,0x00000011,0x00000021,0x00000000,0x00040047,0x00000011,
	0x00000022,0x00000000,0x00040047,0x00000015,0x0000000b,0x0000002a,0x00030047,0x0000001c,
	0x00000002,0x00050048,0x0000001c,0x00000000,0x0000000b,0x00000000,0x00050048,0x0000001c,
	0x00000001,0x0000000b,0x00000001,0x00050048,0x0000001c,0x00000002,0x0000000b,0x00000003,
	0x00050048,0x0000001c,0x00000003,0x0000000b,0x00000004,0x00040047,0x0000002b,0x0000001e,
	0x00000001,0x00020013,0x00000002,0x00030021,0x00000003,0x00000002,0x00030016,0x00000006,
	0x00000020,0x00040017,0x00000007,0x00000006,0x00000004,0x00040020,0x00000008,0x00000003,
	0x00000007,0x0004003b,0x00000008,0x00000009,0x00000003,0x00040018,0x0000000a,0x00000007,
	0x00000004,0x00040015,0x0000000b,0x00000020,0x00000000,0x0004002b,0x0000000b,0x0000000c,
	0x00000024,0x0004001c,0x0000000d,0x00000007,0x0000000c,0x0004001c,0x0000000e,0x00000007,
	0x0000000c,0x0005001e,0x0000000f,0x0000000a,0x0000000d,0x0000000e,0x00040020,0x00000010,
	0x00000002,0x0000000f,0x0004003b,0x00000010,0x00000011,0x00000002,0x00040015,0x00000012,
	0x00000020,0x00000001,0x0004002b,0x00000012,0x00000013,0x00000002,0x00040020,0x00000014,
	0x00000001,0x00000012,0x0004003b,0x00000014,0x00000015,0x00000001,0x00040020,0x00000017,
	0x00000002,0x00000007,0x0004002b,0x0000000b,0x0000001a,0x00000001,0x0004001c,0x0000001b,
	0x00000006,0x0000001a,0x0006001e,0x0000001c,0x00000007,0x00000006,0x0000001b,0x0000001b,
	0x00040020,0x0000001d,0x00000003,0x0000001c,0x0004003b,0x0000001d,0x0000001e,0x00000003,
	0x0004002b,0x00000012,0x0000001f,0x00000000,0x00040020,0x00000020,0x00000002,0x0000000a,
	0x0004002b,0x00000012,0x00000023,0x00000001,0x00040017,0x00000029,0x00000006,0x00000003,
	0x00040020,0x0000002a,0x00000003,0x00000029,0x0004003b,0x0000002a,0x0000002b,0x00000003,
	0x00050036,0x00000002,0x00000004,0x00000000,0x00000003,0x000200f8,0x00000005,0x0004003d,
	0x00000012,0x00000016,0x00000015,0x00060041,0x00000017,0x00000018,0x00000011,0x00000013,
	0x00000016,0x0004003d,0x00000007,0x00000019,0x00000018,0x0003003e,0x00000009,0x00000019,
	0x00050041,0x00000020,0x00000021,0x00000011,0x0000001f,0x0004003d,0x0000000a,0x00000022,
	0x00000021,0x0004003d,0x00000012,0x00000024,0x00000015,0x00060041,0x00000017,0x00000025,
	0x00000011,0x00000023,0x00000024,0x0004003d,0x00000007,0x00000026,0x00000025,0x00050091,
	0x00000007,0x00000027,0x00000022,0x00000026,0x00050041,0x00000008,0x00000028,0x0000001e,
	0x0000001f,0x0003003e,0x00000028,0x00000027,0x00050041,0x00000008,0x0000002c,0x0000001e,
	0x0000001f,0x0004003d,0x00000007,0x0000002d,0x0000002c,0x0008004f,0x00000029,0x0000002e,
	0x0000002d,0x0000002d,0x00000000,0x00000001,0x00000002,0x0003003e,0x0000002b,0x0000002e,
	0x000100fd,0x00010038
};

static const uint32_t cube_frag[] = {
0x07230203,0x00010000,0x0008000b,0x00000033,0x00000000,0x00020011,0x00000001,0x0006000b,
	0x00000001,0x4c534c47,0x6474732e,0x3035342e,0x00000000,0x0003000e,0x00000000,0x00000001,
	0x0008000f,0x00000004,0x00000004,0x6e69616d,0x00000000,0x0000000b,0x0000001f,0x00000027,
	0x00030010,0x00000004,0x00000007,0x00030003,0x00000002,0x000001c2,0x00040005,0x00000004,
	0x6e69616d,0x00000000,0x00030005,0x00000009,0x0000006e,0x00050005,0x0000000b,0x67617266,
	0x736f705f,0x00000000,0x00030005,0x00000013,0x0074696c,0x00040005,0x0000001f,0x6f6c6f63,
	0x00000072,0x00030005,0x00000024,0x00786574,0x00050005,0x00000027,0x63786574,0x64726f6f,
	0x00000000,0x00040047,0x0000000b,0x0000001e,0x00000001,0x00040047,0x0000001f,0x0000001e,
	0x00000000,0x00040047,0x00000024,0x00000021,0x00000001,0x00040047,0x00000024,0x00000022,
	0x00000000,0x00040047,0x00000027,0x0000001e,0x00000000,0x00020013,0x00000002,0x00030021,
	0x00000003,0x00000002,0x00030016,0x00000006,0x00000020,0x00040017,0x00000007,0x00000006,
	0x00000003,0x00040020,0x00000008,0x00000007,0x00000007,0x00040020,0x0000000a,0x00000001,
	0x00000007,0x0004003b,0x0000000a,0x0000000b,0x00000001,0x00040020,0x00000012,0x00000007,
	0x00000006,0x0004002b,0x00000006,0x00000014,0x3e800000,0x0004002b,0x00000006,0x00000015,
	0xbe4511a3,0x0004002b,0x00000006,0x00000016,0x3e4511a3,0x0004002b,0x00000006,0x00000017,
	0x3f76560c,0x0006002c,0x00000007,0x00000018,0x00000015,0x00000016,0x00000017,0x00040017,
	0x0000001d,0x00000006,0x00000004,0x00040020,0x0000001e,0x00000003,0x0000001d,0x0004003b,
	0x0000001e,0x0000001f,0x00000003,0x00090019,0x00000021,0x00000006,0x00000001,0x00000000,
	0x00000000,0x00000000,0x00000001,0x00000000,0x0003001b,0x00000022,0x00000021,0x00040020,
	0x00000023,0x00000000,0x00000022,0x0004003b,0x00000023,0x00000024,0x00000000,0x00040020,
	0x00000026,0x00000001,0x0000001d,0x0004003b,0x00000026,0x00000027,0x00000001,0x00040017,
	0x00000028,0x00000006,0x00000002,0x0004002b,0x00000006,0x0000002e,0x3f800000,0x00050036,
	0x00000002,0x00000004,0x00000000,0x00000003,0x000200f8,0x00000005,0x0004003b,0x00000008,
	0x00000009,0x00000007,0x0004003b,0x00000012,0x00000013,0x00000007,0x0004003d,0x00000007,
	0x0000000c,0x0000000b,0x000400cf,0x00000007,0x0000000d,0x0000000c,0x0004003d,0x00000007,
	0x0000000e,0x0000000b,0x000400d0,0x00000007,0x0000000f,0x0000000e,0x0007000c,0x00000007,
	0x00000010,0x00000001,0x00000044,0x0000000d,0x0000000f,0x0006000c,0x00000007,0x00000011,
	0x00000001,0x00000045,0x00000010,0x0003003e,0x00000009,0x00000011,0x0004003d,0x00000007,
	0x00000019,0x00000009,0x00050094,0x00000006,0x0000001a,0x00000018,0x00000019,0x0006000c,
	0x00000006,0x0000001b,0x00000001,0x00000004,0x0000001a,0x0007000c,0x00000006,0x0000001c,
	0x00000001,0x00000028,0x00000014,0x0000001b,0x0003003e,0x00000013,0x0000001c,0x0004003d,
	0x00000006,0x00000020,0x00000013,0x0004003d,0x00000022,0x00000025,0x00000024,0x0004003d,
	0x0000001d,0x00000029,0x00000027,0x0007004f,0x00000028,0x0000002a,0x00000029,0x00000029,
	0x00000000,0x00000001,0x00050057,0x0000001d,0x0000002b,0x00000025,0x0000002a,0x0008004f,
	0x00000007,0x0000002c,0x0000002b,0x0000002b,0x00000000,0x00000001,0x00000002,0x0005008e,
	0x00000007,0x0000002d,0x0000002c,0x00000020,0x00050051,0x00000006,0x0000002f,0x0000002d,
	0x00000000,0x00050051,0x00000006,0x00000030,0x0000002d,0x00000001,0x00050051,0x00000006,
	0x00000031,0x0000002d,0x00000002,0x00070050,0x0000001d,0x00000032,0x0000002f,0x00000030,
	0x00000031,0x0000002e,0x0003003e,0x0000001f,0x00000032,0x000100fd,0x00010038
};

#define CHECK(x)                                                                                                       \
   do {                                                                                                                \
      VkResult r_ = (x);                                                                                               \
      if (r_ != VK_SUCCESS) {                                                                                          \
         fprintf(stderr, "vkdraw: %s failed (%d) at line %d\n", #x, r_, __LINE__);                                     \
         exit(1);                                                                                                      \
      }                                                                                                                \
   } while (0)

static VkInstance instance;
static VkPhysicalDevice pdev;
static VkDevice dev;
static VkQueue queue;
static VkCommandPool pool;
static VkPhysicalDeviceMemoryProperties memprops;
/* the linear mode's extensions */
static int want_linear;

static void start(const char *name) {
   VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_1};
   VkInstanceCreateInfo ici = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
   CHECK(vkCreateInstance(&ici, NULL, &instance));
   uint32_t n = 16;
   VkPhysicalDevice all[16];
   CHECK(vkEnumeratePhysicalDevices(instance, &n, all));
   pdev = VK_NULL_HANDLE;
   for (uint32_t i = 0; i < n; i++) {
      VkPhysicalDeviceProperties p;
      vkGetPhysicalDeviceProperties(all[i], &p);
      if (strstr(p.deviceName, name)) {
         pdev = all[i];
         fprintf(stderr, "vkdraw: on %s\n", p.deviceName);
         break;
      }
   }
   if (!pdev) {
      fprintf(stderr, "vkdraw: no device called %s\n", name);
      exit(1);
   }
   vkGetPhysicalDeviceMemoryProperties(pdev, &memprops);
   float priority = 1.0f;
   VkDeviceQueueCreateInfo qci = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                  .queueFamilyIndex = 0,
                                  .queueCount = 1,
                                  .pQueuePriorities = &priority};
   static const char *const linear_exts[] = {"VK_KHR_external_memory_fd", "VK_EXT_external_memory_dma_buf",
                                             "VK_KHR_image_format_list", "VK_EXT_image_drm_format_modifier"};
   VkDeviceCreateInfo dci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                             .queueCreateInfoCount = 1,
                             .pQueueCreateInfos = &qci,
                             .enabledExtensionCount = want_linear ? 4 : 0,
                             .ppEnabledExtensionNames = linear_exts};
   CHECK(vkCreateDevice(pdev, &dci, NULL, &dev));
   vkGetDeviceQueue(dev, 0, 0, &queue);
   VkCommandPoolCreateInfo pci = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = 0};
   CHECK(vkCreateCommandPool(dev, &pci, NULL, &pool));
}

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) {
   for (uint32_t i = 0; i < memprops.memoryTypeCount; i++)
      if ((bits & (1u << i)) && (memprops.memoryTypes[i].propertyFlags & want) == want)
         return i;
   fprintf(stderr, "vkdraw: no memory type %x for %x\n", want, bits);
   exit(1);
}

struct buffer {
   VkBuffer buffer;
   VkDeviceMemory memory;
   void *map;
};

static struct buffer buffer(VkDeviceSize size, VkBufferUsageFlags usage) {
   struct buffer b;
   VkBufferCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = usage};
   CHECK(vkCreateBuffer(dev, &ci, NULL, &b.buffer));
   VkMemoryRequirements req;
   vkGetBufferMemoryRequirements(dev, b.buffer, &req);
   VkMemoryAllocateInfo ai = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = req.size,
      .memoryTypeIndex =
         memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)};
   CHECK(vkAllocateMemory(dev, &ai, NULL, &b.memory));
   CHECK(vkBindBufferMemory(dev, b.buffer, b.memory, 0));
   CHECK(vkMapMemory(dev, b.memory, 0, VK_WHOLE_SIZE, 0, &b.map));
   return b;
}

static VkImage image(uint32_t w, uint32_t h, VkFormat format, VkImageUsageFlags usage) {
   VkImage img;
   VkImageCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                           .imageType = VK_IMAGE_TYPE_2D,
                           .format = format,
                           .extent = {w, h, 1},
                           .mipLevels = 1,
                           .arrayLayers = 1,
                           .samples = VK_SAMPLE_COUNT_1_BIT,
                           .tiling = VK_IMAGE_TILING_OPTIMAL,
                           .usage = usage};
   CHECK(vkCreateImage(dev, &ci, NULL, &img));
   VkMemoryRequirements req;
   vkGetImageMemoryRequirements(dev, img, &req);
   VkMemoryAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                              .allocationSize = req.size,
                              .memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)};
   VkDeviceMemory mem;
   CHECK(vkAllocateMemory(dev, &ai, NULL, &mem));
   CHECK(vkBindImageMemory(dev, img, mem, 0));
   return img;
}

static VkImageView view(VkImage img, VkFormat format, VkImageAspectFlags aspect) {
   VkImageView v;
   VkImageViewCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                               .image = img,
                               .viewType = VK_IMAGE_VIEW_TYPE_2D,
                               .format = format,
                               .subresourceRange = {aspect, 0, 1, 0, 1}};
   CHECK(vkCreateImageView(dev, &ci, NULL, &v));
   return v;
}

static VkCommandBuffer begin(void) {
   VkCommandBuffer cmd;
   VkCommandBufferAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                                     .commandPool = pool,
                                     .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                                     .commandBufferCount = 1};
   CHECK(vkAllocateCommandBuffers(dev, &ai, &cmd));
   VkCommandBufferBeginInfo bi = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
   CHECK(vkBeginCommandBuffer(cmd, &bi));
   return cmd;
}

static void finish(VkCommandBuffer cmd) {
   CHECK(vkEndCommandBuffer(cmd));
   VkFence fence;
   VkFenceCreateInfo fci = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
   CHECK(vkCreateFence(dev, &fci, NULL, &fence));
   VkSubmitInfo si = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd};
   CHECK(vkQueueSubmit(queue, 1, &si, fence));
   CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 60ull * 1000 * 1000 * 1000));
   vkDestroyFence(dev, fence, NULL);
}

/* an image's layout from one to another, between transfers and their neighbours (all of them waited for) */
static void layout(VkCommandBuffer cmd, VkImage img, VkImageAspectFlags aspect, VkImageLayout from, VkImageLayout to) {
   VkImageMemoryBarrier b = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                             .srcAccessMask = VK_ACCESS_MEMORY_WRITE_BIT,
                             .dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT,
                             .oldLayout = from,
                             .newLayout = to,
                             .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                             .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                             .image = img,
                             .subresourceRange = {aspect, 0, 1, 0, 1}};
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, NULL, 0, NULL,
                        1, &b);
}

static void transfers_done(VkCommandBuffer cmd) {
   VkMemoryBarrier b = {.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                        .srcAccessMask = VK_ACCESS_MEMORY_WRITE_BIT,
                        .dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT};
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 1, &b, 0, NULL,
                        0, NULL);
}

static VkRenderPass render_pass(VkFormat color, VkFormat depth) {
   VkAttachmentDescription a[2] = {
      {.format = color,
       .samples = VK_SAMPLE_COUNT_1_BIT,
       .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
       .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
       .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
       .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
       .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
       .finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL},
      {.format = depth,
       .samples = VK_SAMPLE_COUNT_1_BIT,
       .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
       .storeOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
       .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
       .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
       .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
       .finalLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL}};
   VkAttachmentReference cref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
   VkAttachmentReference dref = {1, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL};
   VkSubpassDescription sub = {.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
                               .colorAttachmentCount = 1,
                               .pColorAttachments = &cref,
                               .pDepthStencilAttachment = depth ? &dref : NULL};
   VkRenderPassCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
                                .attachmentCount = depth ? 2 : 1,
                                .pAttachments = a,
                                .subpassCount = 1,
                                .pSubpasses = &sub};
   VkRenderPass rp;
   CHECK(vkCreateRenderPass(dev, &ci, NULL, &rp));
   return rp;
}

static void write_file(const char *path, const void *data, size_t len) {
   FILE *f = fopen(path, "wb");
   if (!f || fwrite(data, 1, len, f) != len) {
      fprintf(stderr, "vkdraw: cannot write %s\n", path);
      exit(1);
   }
   fclose(f);
}

static void copy_region(VkCommandBuffer cmd, VkImage img, VkBuffer buf, VkDeviceSize offset, uint32_t row,
                        uint32_t w, uint32_t h) {
   VkBufferImageCopy r = {.bufferOffset = offset,
                          .bufferRowLength = row,
                          .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                          .imageExtent = {w, h, 1}};
   vkCmdCopyImageToBuffer(cmd, img, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buf, 1, &r);
}

/* a 32x32 image of `pattern`, sent through a host visible buffer, left ready to be read (as `final`) */
static VkImage texture(VkCommandBuffer cmd, int checker, VkImageLayout final, VkImageUsageFlags usage) {
   struct buffer staging = buffer(32 * 32 * 4, VK_BUFFER_USAGE_TRANSFER_SRC_BIT);
   uint8_t *t = staging.map;
   for (int y = 0; y < 32; y++)
      for (int x = 0; x < 32; x++) {
         uint8_t *p = t + (y * 32 + x) * 4;
         if (checker) {
            int on = ((x / 8) + (y / 8)) & 1;
            p[0] = on ? 240 : 40, p[1] = on ? 200 : 60, p[2] = on ? 40 : 200, p[3] = 255;
         } else {
            p[0] = x * 8, p[1] = y * 8, p[2] = 128, p[3] = 255;
         }
      }
   VkImage img = image(32, 32, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_TRANSFER_DST_BIT | usage);
   layout(cmd, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
   VkBufferImageCopy r = {.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, .imageExtent = {32, 32, 1}};
   vkCmdCopyBufferToImage(cmd, staging.buffer, img, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &r);
   layout(cmd, img, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, final);
   return img;
}

static void copies(const char *out) {
   const uint32_t W = 64;
   VkCommandBuffer cmd = begin();
   /* A: a render pass's clear (red) */
   VkImage a = image(W, W, VK_FORMAT_R8G8B8A8_UNORM,
                     VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
   VkImageView av = view(a, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_ASPECT_COLOR_BIT);
   VkRenderPass rp = render_pass(VK_FORMAT_R8G8B8A8_UNORM, 0);
   VkFramebuffer fb;
   VkFramebufferCreateInfo fci = {.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                                  .renderPass = rp,
                                  .attachmentCount = 1,
                                  .pAttachments = &av,
                                  .width = W,
                                  .height = W,
                                  .layers = 1};
   CHECK(vkCreateFramebuffer(dev, &fci, NULL, &fb));
   VkClearValue red = {.color = {{1.0f, 0.0f, 0.0f, 1.0f}}};
   VkRenderPassBeginInfo rbi = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                .renderPass = rp,
                                .framebuffer = fb,
                                .renderArea = {{0, 0}, {W, W}},
                                .clearValueCount = 1,
                                .pClearValues = &red};
   vkCmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
   vkCmdEndRenderPass(cmd);
   /* B: an image's clear (green) */
   VkImage b = image(W, W, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
   layout(cmd, b, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
   VkClearColorValue green = {{0.0f, 1.0f, 0.0f, 1.0f}};
   VkImageSubresourceRange all = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
   vkCmdClearColorImage(cmd, b, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &green, 1, &all);
   layout(cmd, b, VK_IMAGE_ASPECT_COLOR_BIT, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
   /* C: a gradient from a host visible buffer */
   VkImage c = texture(cmd, 0, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
   /* into the picture: A everywhere, B's top left quarter at the top right, C at the bottom left */
   struct buffer pic = buffer(W * W * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT);
   copy_region(cmd, a, pic.buffer, 0, 0, W, W);
   transfers_done(cmd);
   copy_region(cmd, b, pic.buffer, (W / 2) * 4, W, W / 2, W / 2);
   copy_region(cmd, c, pic.buffer, (W / 2) * W * 4, W, 32, 32);
   transfers_done(cmd);
   /* the last row yellow (a fill), and four white pixels at the start of the row above (an update) */
   vkCmdFillBuffer(cmd, pic.buffer, (W - 1) * W * 4, W * 4, 0xff00ffffu);
   uint32_t white[4] = {0xffffffffu, 0xffffffffu, 0xffffffffu, 0xffffffffu};
   vkCmdUpdateBuffer(cmd, pic.buffer, (W - 2) * W * 4, sizeof white, white);
   finish(cmd);
   write_file(out, pic.map, W * W * 4);
}

/* 4x4 matrices, column after column (as GLSL) */
typedef float mat4[16];

static void mul(mat4 out, const mat4 a, const mat4 b) {
   mat4 r;
   for (int c = 0; c < 4; c++)
      for (int row = 0; row < 4; row++) {
         float s = 0;
         for (int k = 0; k < 4; k++)
            s += a[k * 4 + row] * b[c * 4 + k];
         r[c * 4 + row] = s;
      }
   memcpy(out, r, sizeof r);
}

static double seconds(void) {
   struct timespec t;
   clock_gettime(CLOCK_MONOTONIC, &t);
   return t.tv_sec + t.tv_nsec * 1e-9;
}

/* Reads and writes of mapped host visible memory, timed: 64 KiB, a word at a time, a few times over (after a first
 * pass, untimed: the pages are faulted in then, which is not what is measured). */
static void window(void) {
   const uint32_t words = 16384, passes = 4;
   struct buffer b = buffer(words * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT);
   volatile uint32_t *p = b.map;
   for (uint32_t i = 0; i < words; i++)
      p[i] = 0;
   double t = seconds();
   for (uint32_t k = 0; k < passes; k++)
      for (uint32_t i = 0; i < words; i++)
         p[i] = i ^ k;
   double write = seconds() - t;
   uint32_t sum = 0;
   t = seconds();
   for (uint32_t k = 0; k < passes; k++)
      for (uint32_t i = 0; i < words; i++)
         sum += p[i];
   double read = seconds() - t;
   uint32_t n = words * passes;
   printf("window: %u writes %.0f ns each, %u reads %.0f ns each (sum %u)\n", n, write / n * 1e9, n, read / n * 1e9,
          sum);
}

/* 256 MiB from the program's memory into mapped host visible memory (memcpy), copied to a device-local buffer, back
 * over the zeroed staging buffer, and compared with what was written; each step timed. */
static void upload(void) {
   const VkDeviceSize size = 256u << 20;
   struct buffer staging = buffer(size, VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT);
   VkBuffer local;
   VkBufferCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                            .size = size,
                            .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT};
   CHECK(vkCreateBuffer(dev, &ci, NULL, &local));
   VkMemoryRequirements req;
   vkGetBufferMemoryRequirements(dev, local, &req);
   VkMemoryAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                              .allocationSize = req.size,
                              .memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)};
   VkDeviceMemory mem;
   CHECK(vkAllocateMemory(dev, &ai, NULL, &mem));
   CHECK(vkBindBufferMemory(dev, local, mem, 0));
   uint64_t *src = malloc(size);
   for (size_t i = 0; i < size / 8; i++)
      src[i] = i * 0x9e3779b97f4a7c15ull;
   double t = seconds();
   memcpy(staging.map, src, size);
   double write = seconds() - t;
   VkBufferCopy whole = {0, 0, size};
   t = seconds();
   VkCommandBuffer cmd = begin();
   vkCmdCopyBuffer(cmd, staging.buffer, local, 1, &whole);
   finish(cmd);
   double up = seconds() - t;
   memset(staging.map, 0, size);
   t = seconds();
   cmd = begin();
   vkCmdCopyBuffer(cmd, local, staging.buffer, 1, &whole);
   finish(cmd);
   double down = seconds() - t;
   t = seconds();
   int same = !memcmp(staging.map, src, size);
   double read = seconds() - t;
   double mb = size / 1e6;
   printf("upload: 256 MiB written %.2f s (%.0f MB/s), to the GPU %.2f s, back %.2f s, read %.2f s (%.0f MB/s), %s\n",
          write, mb / write, up, down, read, mb / read, same ? "same" : "DIFFERENT");
   free(src);
}

static void cube(const char *out, int linear) {
   const uint32_t W = 256;
   VkCommandBuffer cmd = begin();
   VkImage tex = texture(cmd, 1, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_IMAGE_USAGE_SAMPLED_BIT);
   VkImageView texv = view(tex, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_ASPECT_COLOR_BIT);
   VkSampler sampler;
   VkSamplerCreateInfo sci = {.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
                              .magFilter = VK_FILTER_NEAREST,
                              .minFilter = VK_FILTER_NEAREST,
                              .mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST,
                              .addressModeU = VK_SAMPLER_ADDRESS_MODE_REPEAT,
                              .addressModeV = VK_SAMPLER_ADDRESS_MODE_REPEAT,
                              .addressModeW = VK_SAMPLER_ADDRESS_MODE_REPEAT,
                              .maxLod = 0.0f};
   CHECK(vkCreateSampler(dev, &sci, NULL, &sampler));

   /* the scene: the matrix, then each vertex's position and texture coordinate */
   struct buffer scene = buffer(16 * 4 + 36 * 16 * 2, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT);
   float *s = scene.map;
   float *pos = s + 16, *uv = s + 16 + 36 * 4;
   int v = 0;
   for (int axis = 0; axis < 3; axis++)
      for (int sign = -1; sign <= 1; sign += 2) {
         static const float q[6][2] = {{-1, -1}, {1, -1}, {1, 1}, {-1, -1}, {1, 1}, {-1, 1}};
         for (int k = 0; k < 6; k++, v++) {
            float p[3];
            p[axis] = sign;
            p[(axis + 1) % 3] = q[k][0] * sign;
            p[(axis + 2) % 3] = q[k][1];
            pos[v * 4 + 0] = p[0], pos[v * 4 + 1] = p[1], pos[v * 4 + 2] = p[2], pos[v * 4 + 3] = 1;
            uv[v * 4 + 0] = (q[k][0] + 1) * 0.5f, uv[v * 4 + 1] = (q[k][1] + 1) * 0.5f, uv[v * 4 + 2] = 0, uv[v * 4 + 3] = 0;
         }
      }
   /* perspective (45 degrees, y down as Vulkan's), a view from above and in front, the cube turned */
   float f = 1.0f / tanf(22.5f * 3.14159265f / 180.0f), n = 0.1f, fa = 100.0f;
   mat4 proj = {f, 0, 0, 0, 0, -f, 0, 0, 0, 0, fa / (n - fa), -1, 0, 0, n * fa / (n - fa), 0};
   mat4 look = {1, 0, 0, 0, 0, 0.857493f, 0.514496f, 0, 0, -0.514496f, 0.857493f, 0, 0, 0, -5.830952f, 1};
   float t = 0.6f;
   mat4 model = {cosf(t), 0, -sinf(t), 0, 0, 1, 0, 0, sinf(t), 0, cosf(t), 0, 0, 0, 0, 1};
   mat4 pv;
   mul(pv, proj, look);
   mul(s, pv, model);

   VkDescriptorSetLayoutBinding binds[2] = {
      {0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL},
      {1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT, NULL}};
   VkDescriptorSetLayoutCreateInfo dlci = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                                           .bindingCount = 2,
                                           .pBindings = binds};
   VkDescriptorSetLayout dsl;
   CHECK(vkCreateDescriptorSetLayout(dev, &dlci, NULL, &dsl));
   VkPipelineLayoutCreateInfo plci = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &dsl};
   VkPipelineLayout pl;
   CHECK(vkCreatePipelineLayout(dev, &plci, NULL, &pl));
   VkDescriptorPoolSize sizes[2] = {{VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1}, {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1}};
   VkDescriptorPoolCreateInfo dpci = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                                      .maxSets = 1,
                                      .poolSizeCount = 2,
                                      .pPoolSizes = sizes};
   VkDescriptorPool dp;
   CHECK(vkCreateDescriptorPool(dev, &dpci, NULL, &dp));
   VkDescriptorSetAllocateInfo dsai = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                       .descriptorPool = dp,
                                       .descriptorSetCount = 1,
                                       .pSetLayouts = &dsl};
   VkDescriptorSet set;
   CHECK(vkAllocateDescriptorSets(dev, &dsai, &set));
   VkDescriptorBufferInfo bi = {scene.buffer, 0, VK_WHOLE_SIZE};
   VkDescriptorImageInfo ii = {sampler, texv, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
   VkWriteDescriptorSet w[2] = {{.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                 .dstSet = set,
                                 .dstBinding = 0,
                                 .descriptorCount = 1,
                                 .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                                 .pBufferInfo = &bi},
                                {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                 .dstSet = set,
                                 .dstBinding = 1,
                                 .descriptorCount = 1,
                                 .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                                 .pImageInfo = &ii}};
   vkUpdateDescriptorSets(dev, 2, w, 0, NULL);

   VkImage color;
   struct buffer lin = {0};
   if (linear) {
      /* as a swapchain's image: linear by its modifier, its memory exportable as a dma-buf, host visible */
      const uint64_t mod = 0; /* DRM_FORMAT_MOD_LINEAR */
      VkImageDrmFormatModifierListCreateInfoEXT mods = {
         .sType = VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
         .drmFormatModifierCount = 1,
         .pDrmFormatModifiers = &mod};
      VkExternalMemoryImageCreateInfo ext = {.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
                                             .pNext = &mods,
                                             .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
      VkImageCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                              .pNext = &ext,
                              .imageType = VK_IMAGE_TYPE_2D,
                              .format = VK_FORMAT_R8G8B8A8_UNORM,
                              .extent = {W, W, 1},
                              .mipLevels = 1,
                              .arrayLayers = 1,
                              .samples = VK_SAMPLE_COUNT_1_BIT,
                              .tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
                              .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT};
      CHECK(vkCreateImage(dev, &ci, NULL, &color));
      VkMemoryRequirements req;
      vkGetImageMemoryRequirements(dev, color, &req);
      VkExportMemoryAllocateInfo export = {.sType = VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
                                           .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
      VkMemoryAllocateInfo ai = {
         .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
         .pNext = &export,
         .allocationSize = req.size,
         .memoryTypeIndex =
            memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)};
      CHECK(vkAllocateMemory(dev, &ai, NULL, &lin.memory));
      CHECK(vkBindImageMemory(dev, color, lin.memory, 0));
      CHECK(vkMapMemory(dev, lin.memory, 0, VK_WHOLE_SIZE, 0, &lin.map));
   } else {
      color = image(W, W, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
   }
   VkImage depth = image(W, W, VK_FORMAT_D16_UNORM, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT);
   VkImageView att[2] = {view(color, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_ASPECT_COLOR_BIT),
                         view(depth, VK_FORMAT_D16_UNORM, VK_IMAGE_ASPECT_DEPTH_BIT)};
   VkRenderPass rp = render_pass(VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_D16_UNORM);
   VkFramebuffer fb;
   VkFramebufferCreateInfo fci = {.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                                  .renderPass = rp,
                                  .attachmentCount = 2,
                                  .pAttachments = att,
                                  .width = W,
                                  .height = W,
                                  .layers = 1};
   CHECK(vkCreateFramebuffer(dev, &fci, NULL, &fb));

   VkShaderModule mods[2];
   VkShaderModuleCreateInfo smci = {.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = sizeof cube_vert, .pCode = cube_vert};
   CHECK(vkCreateShaderModule(dev, &smci, NULL, &mods[0]));
   smci.codeSize = sizeof cube_frag, smci.pCode = cube_frag;
   CHECK(vkCreateShaderModule(dev, &smci, NULL, &mods[1]));
   VkPipelineShaderStageCreateInfo stages[2] = {
      {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = mods[0], .pName = "main"},
      {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = mods[1], .pName = "main"}};
   VkPipelineVertexInputStateCreateInfo vi = {.sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
   VkPipelineInputAssemblyStateCreateInfo ia = {.sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                                                .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
   VkPipelineViewportStateCreateInfo vp = {.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, .viewportCount = 1, .scissorCount = 1};
   VkPipelineRasterizationStateCreateInfo rs = {.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                                                .polygonMode = VK_POLYGON_MODE_FILL,
                                                .cullMode = VK_CULL_MODE_BACK_BIT,
                                                .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE,
                                                .lineWidth = 1.0f};
   VkPipelineMultisampleStateCreateInfo ms = {.sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
                                              .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT};
   VkPipelineDepthStencilStateCreateInfo ds = {.sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
                                               .depthTestEnable = VK_TRUE,
                                               .depthWriteEnable = VK_TRUE,
                                               .depthCompareOp = VK_COMPARE_OP_LESS};
   VkPipelineColorBlendAttachmentState cba = {.colorWriteMask = 0xf};
   VkPipelineColorBlendStateCreateInfo cb = {.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                                             .attachmentCount = 1,
                                             .pAttachments = &cba};
   VkDynamicState dyn[2] = {VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR};
   VkPipelineDynamicStateCreateInfo dy = {.sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO, .dynamicStateCount = 2, .pDynamicStates = dyn};
   VkGraphicsPipelineCreateInfo gci = {.sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
                                       .stageCount = 2,
                                       .pStages = stages,
                                       .pVertexInputState = &vi,
                                       .pInputAssemblyState = &ia,
                                       .pViewportState = &vp,
                                       .pRasterizationState = &rs,
                                       .pMultisampleState = &ms,
                                       .pDepthStencilState = &ds,
                                       .pColorBlendState = &cb,
                                       .pDynamicState = &dy,
                                       .layout = pl,
                                       .renderPass = rp};
   VkPipeline pipe;
   CHECK(vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gci, NULL, &pipe));

   VkClearValue clears[2] = {{.color = {{0.2f, 0.2f, 0.2f, 1.0f}}}, {.depthStencil = {1.0f, 0}}};
   VkRenderPassBeginInfo rbi = {.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                .renderPass = rp,
                                .framebuffer = fb,
                                .renderArea = {{0, 0}, {W, W}},
                                .clearValueCount = 2,
                                .pClearValues = clears};
   vkCmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
   vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
   vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pl, 0, 1, &set, 0, NULL);
   VkViewport viewport = {0, 0, (float)W, (float)W, 0.0f, 1.0f};
   VkRect2D scissor = {{0, 0}, {W, W}};
   vkCmdSetViewport(cmd, 0, 1, &viewport);
   vkCmdSetScissor(cmd, 0, 1, &scissor);
   vkCmdDraw(cmd, 36, 1, 0, 0);
   vkCmdEndRenderPass(cmd);
   if (linear) {
      /* the pixels where the image's memory has them */
      finish(cmd);
      VkImageSubresource sub = {VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT, 0, 0};
      VkSubresourceLayout l;
      vkGetImageSubresourceLayout(dev, color, &sub, &l);
      uint8_t *pic = malloc(W * W * 4);
      for (uint32_t y = 0; y < W; y++)
         memcpy(pic + y * W * 4, (uint8_t *)lin.map + l.offset + y * l.rowPitch, W * 4);
      write_file(out, pic, W * W * 4);
      return;
   }
   struct buffer pic = buffer(W * W * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT);
   copy_region(cmd, color, pic.buffer, 0, 0, W, W);
   finish(cmd);
   write_file(out, pic.map, W * W * 4);
}

static uint8_t *read_file(const char *path, long *len) {
   FILE *f = fopen(path, "rb");
   if (!f) {
      fprintf(stderr, "vkdraw: cannot read %s\n", path);
      exit(1);
   }
   fseek(f, 0, SEEK_END);
   *len = ftell(f);
   fseek(f, 0, SEEK_SET);
   uint8_t *d = malloc(*len);
   if (fread(d, 1, *len, f) != (size_t)*len)
      exit(1);
   fclose(f);
   return d;
}

static void compare(const char *pa, const char *pb) {
   long la, lb;
   uint8_t *a = read_file(pa, &la), *b = read_file(pb, &lb);
   if (la != lb) {
      printf("differ in size %ld %ld\n", la, lb);
      return;
   }
   long n = 0, drawn = 0;
   int max = 0;
   for (long i = 0; i < la; i += 4) {
      int d = 0;
      for (int k = 0; k < 4; k++) {
         int x = abs(a[i + k] - b[i + k]);
         if (x > d)
            d = x;
      }
      if (d > max)
         max = d;
      if (d > 8)
         n++;
      if (memcmp(a + i, a, 4))
         drawn++;
   }
   printf("differ %ld of %ld max %d drawn %ld\n", n, la / 4, max, drawn);
}

int main(int argc, char **argv) {
   if (argc == 3 && !strcmp(argv[1], "window")) {
      start(argv[2]);
      window();
      return 0;
   }
   if (argc == 3 && !strcmp(argv[1], "upload")) {
      start(argv[2]);
      upload();
      return 0;
   }
   if (argc == 4 && !strcmp(argv[1], "compare")) {
      compare(argv[2], argv[3]);
      return 0;
   }
   if (argc != 4) {
      fprintf(stderr,
              "usage: vkdraw copies|cube|linear <device> <out> | vkdraw window|upload <device> | vkdraw compare <a> <b>\n");
      return 2;
   }
   want_linear = !strcmp(argv[1], "linear");
   start(argv[2]);
   if (!strcmp(argv[1], "copies"))
      copies(argv[3]);
   else if (!strcmp(argv[1], "cube") || want_linear)
      cube(argv[3], want_linear);
   else
      return 2;
   printf("drew %s\n", argv[3]);
   return 0;
}
