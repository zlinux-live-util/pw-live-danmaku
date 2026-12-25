// C ABI bridge to pw-video-simple-interface's PipeWire video node.
//
// The unified Rust program owns everything except this file and the submodule: it renders frames
// into BGRA buffers and invokes pw_bridge_frame_callback through this bridge. Keeping the bridge
// this thin is deliberate: no rendering, protocol or state lives in C++.
#include "pwvideo.hpp"

#include <cstring>
#include <exception>
#include <memory>
#include <string>

extern "C" {

typedef void (*pw_bridge_frame_cb)(uint8_t* dst, int stride, int width, int height, void* user);
typedef void (*pw_bridge_state_cb)(int streaming, void* user);

struct pw_bridge_options {
  int width;
  int height;
  int fps;
  const char* node_name;
  const char* node_desc;
  const char* app_name;
  int verbose;
};

struct pw_bridge {
  std::unique_ptr<pwvideo::VideoNode> node;
  pw_bridge_frame_cb frame_cb;
  pw_bridge_state_cb state_cb;
  void* user;
  char error[1024];
};

// `pw_bridge_create` has no bridge object to store an error in when construction fails.
// Keep the message in a thread-local slot so the Rust caller can retrieve it after a nullptr
// return instead of losing the exception text.
static thread_local char g_create_error[1024] = "";

static void set_error(pw_bridge* bridge, const char* msg) {
  if (!bridge) return;
  std::strncpy(bridge->error, msg ? msg : "unknown error", sizeof(bridge->error) - 1);
  bridge->error[sizeof(bridge->error) - 1] = '\0';
}

static void set_create_error(const char* msg) {
  std::strncpy(g_create_error, msg ? msg : "unknown error", sizeof(g_create_error) - 1);
  g_create_error[sizeof(g_create_error) - 1] = '\0';
}

pw_bridge* pw_bridge_create(const pw_bridge_options* opt, pw_bridge_frame_cb frame_cb,
                            pw_bridge_state_cb state_cb, void* user) {
  auto* bridge = new (std::nothrow) pw_bridge();
  if (!bridge) return nullptr;
  bridge->frame_cb = frame_cb;
  bridge->state_cb = state_cb;
  bridge->user = user;
  bridge->error[0] = '\0';
  try {
    pwvideo::Options o;
    if (opt) {
      if (opt->width > 0) o.width = opt->width;
      if (opt->height > 0) o.height = opt->height;
      if (opt->fps > 0) o.fpsCap = opt->fps;
      if (opt->node_name) o.nodeName = opt->node_name;
      if (opt->node_desc) o.nodeDescription = opt->node_desc;
      if (opt->app_name) o.appName = opt->app_name;
      o.verbose = opt->verbose != 0;
    }
    o.handleSignals = false;
    o.onStreaming = [bridge](bool streaming) {
      if (bridge->state_cb) bridge->state_cb(streaming ? 1 : 0, bridge->user);
    };
    pwvideo::FrameProvider provider = [bridge](uint8_t* dst, int stride, int w, int h) {
      if (bridge->frame_cb) bridge->frame_cb(dst, stride, w, h, bridge->user);
    };
    bridge->node = std::make_unique<pwvideo::VideoNode>(o, provider);
  } catch (const std::exception& e) {
    set_create_error(e.what());
    delete bridge;
    return nullptr;
  } catch (...) {
    set_create_error("unknown error creating video node");
    delete bridge;
    return nullptr;
  }
  return bridge;
}

const char* pw_bridge_last_create_error() { return g_create_error; }

int pw_bridge_start(pw_bridge* bridge) {
  if (!bridge || !bridge->node) return -1;
  try {
    bridge->node->start();
    return 0;
  } catch (const std::exception& e) {
    set_error(bridge, e.what());
    return -1;
  } catch (...) {
    set_error(bridge, "unknown error starting video node");
    return -1;
  }
}

void pw_bridge_run(pw_bridge* bridge) {
  if (!bridge || !bridge->node) return;
  try {
    bridge->node->run();
  } catch (const std::exception& e) {
    set_error(bridge, e.what());
  } catch (...) {
    set_error(bridge, "unknown error running video node");
  }
}

void pw_bridge_quit(pw_bridge* bridge) {
  if (bridge && bridge->node) bridge->node->quit();
}

void pw_bridge_stop(pw_bridge* bridge) {
  if (bridge && bridge->node) {
    try {
      bridge->node->stop();
    } catch (...) {
    }
  }
}

int pw_bridge_streaming(pw_bridge* bridge) {
  if (!bridge || !bridge->node) return 0;
  return bridge->node->streaming() ? 1 : 0;
}

const char* pw_bridge_error(pw_bridge* bridge) {
  return bridge ? bridge->error : "null bridge";
}

void pw_bridge_destroy(pw_bridge* bridge) { delete bridge; }

}  // extern "C"
